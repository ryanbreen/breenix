// Native readback fence polling in wait_for_traced references/adapts
// nouveau_fence_wait_busy in nouveau/nouveau_fence.c, Linux v6.8
// e8f897f4afef0031fe618a8e94127a0934896aba (MIT, checked file header).
// The following notice applies to that mechanism; other code retains its
// existing Breenix provenance and license.
/*
 * Copyright (C) 2007 Ben Skeggs.
 * All Rights Reserved.
 *
 * Permission is hereby granted, free of charge, to any person obtaining
 * a copy of this software and associated documentation files (the
 * "Software"), to deal in the Software without restriction, including
 * without limitation the rights to use, copy, modify, merge, publish,
 * distribute, sublicense, and/or sell copies of the Software, and to
 * permit persons to whom the Software is furnished to do so, subject to
 * the following conditions:
 *
 * The above copyright notice and this permission notice (including the
 * next paragraph) shall be included in all copies or substantial
 * portions of the Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
 * EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
 * MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
 * IN NO EVENT SHALL THE COPYRIGHT OWNER(S) AND/OR ITS SUPPLIERS BE
 * LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
 * OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION
 * WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
 *
 */

//! The kernel GPU core: system call 416, `gpu(op, arg, len)` (`docs/gui/gpu.md` section
//! 1.4, argument layouts in `docs/gui/gpu-abi.md`).
//!
//! Per-process contexts and resources behind opaque handles; every stream validated whole
//! before anything reaches the device (`gpu_abi::stream`), against one copy of the buffer
//! ranges it names taken at `SUBMIT`; fences that complete in submission order; waits that
//! time out, take signals and end on a kill; and a watchdog over every device wait the
//! kernel makes, submissions and its own synchronous requests alike, that quarantines the
//! context of one the device has not answered 2 s after it was sent and resets the device
//! when its queue then makes no progress for another 2 s, or when the device faults
//! (section 1.4.1). Two device errors in a row on one context quarantine that context only.
//! The device is the VirGL backend (`virgl`), on ARM64 QEMU in this milestone.
//!
//! `CONTEXT_CREATE` sends only the context's fixed state; `kgpu` warms the fixed rendering
//! catalogue afterwards, one pipeline per step and one step on the device at a time, and
//! after a process-local grace for successful creations, so other requests wait behind
//! at most one step. A step also waits, for at most that grace, for a pause in other
//! requests, so a burst of requests, each sent when the one before it is answered, is
//! split by a step at most once a grace rather than after each request. A draw whose
//! pipeline has not warmed creates its programs in its own submission and waits for no
//! other pipeline (ruling 33, #1725).
//!
//! A fence's result reaching its callers and the device's use of the memory behind it
//! ending are separate events. Every request goes through one queue in order (the backlog,
//! then the control queue), so nothing is dropped when the control queue is full, and each
//! request owns the memory the device may use for it. A submission's holds on its resources
//! end only when the device has returned every request of it, or a reset the device
//! confirmed has ended them; a reset the device does not confirm leaves everything held.
//!
//! Locking: one spin lock over the core, taken with preemption disabled and never by the
//! interrupt handler, which only reads the device's ISR byte, counts an event and wakes the
//! waiters. User memory is copied outside the lock; nothing blocks or waits on the device
//! while holding it, and the reset itself runs on `kgpu` outside it; no path here prints
//! (section 1.4: no kernel output on any path).

pub mod window_targets;
#[cfg(target_arch = "x86_64")]
pub mod framebuffer;
use crate::gpu_completion as completion;
#[cfg(target_arch = "x86_64")]
use crate::gk208::timing::{Submit as SubmitTrace, submit_cost::Phase as SubmitPhase};
mod present_answers;
pub(crate) mod rows;
mod display;
pub mod console;
pub mod panic;
pub(crate) mod panic_layout;
pub mod screen;
use crate::gpu_observation as observation;
mod quota;
mod staging;
mod vertex_arena;
mod compose;
mod completion_timing;
use quota::{Charge, Quota, QuotaCharge};
use staging::Staging;
mod arch;
use arch as platform_config;
pub mod arch_rules;
#[path = "gk208/dma_policy.rs"]
pub mod dma_policy;
pub mod dma;
#[cfg(target_arch = "x86_64")]
pub(crate) mod text;
#[cfg(target_arch="x86_64")]
pub(crate) mod heap;
#[cfg(target_arch = "x86_64")]
pub(crate) mod byte_buffer;
#[cfg(target_arch = "x86_64")]
pub(crate) mod dma_owner;
pub mod dev;
pub mod virgl;
pub mod svga;

#[cfg(target_arch = "x86_64")]
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use rows::Rows;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::Cell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use gpu_abi::errno::{EAGAIN, EDQUOT, EFAULT, EINTR, EINVAL, EIO, ENODEV, ENOMEM, ENOSYS, ETIMEDOUT};
use gpu_abi::stream::{self, Resolver, TargetInfo};
use gpu_abi::{self as abi, readback_reason, capability, fence_status, format, kind, limits, record, test_point, Plain};

use crate::syscall::SyscallResult;
use crate::tracing::providers::gpu::{gauge, GpuPath, GPU_CONTEXTS, GPU_RESOURCES};
use crate::task::waitqueue::{PrepareOutcome, WaitQueueHead};
use dma::{Pages, WordBuf, PAGE};
use dev::{Device, Done, Reap, Request, Tag};
use virgl::{encode, wire};

/// The guest backing one process's resources may hold.
const MEMORY_QUOTA: u64 = 192 << 20;
/// Resource handles per process.
const RESOURCE_QUOTA: usize = 256;
/// The largest buffer.
const BUFFER_MAX: u64 = 128 << 20;
/// Rows per readback transfer are chosen so a band is at most this many bytes.
const READBACK_BAND: usize = 8 << 20;
/// The first observation's poison; the second's is its complement (section 1.8).
const POISON: u32 = 0x3C5A_A5C3;
/// VirGL's renderer keeps a target's row 0 as the transfer's row 0, so the viewport keeps
/// row 0 at the top without a flip.
const FLIP_Y: bool = false;
/// R, the reset budget: from the reset decision to the device back up (section 1.4.1).
const RESET_BUDGET_NS: u64 = 100_000_000;
/// The watchdog examines outstanding work at least this often (section 1.4.1).
const EXAMINE_NS: u64 = 250_000_000;
use completion_timing::POLL_NS;
/// How long a waiter looks for its answer itself, on a device that raises no interrupt,
/// before it sleeps until kgpu's next look. kgpu's timed block ends at the next timer
/// tick, so its 250 us looks came about 0.8 ms late on average, once per request: 5.6 s
/// of the 950-glyph corpus's 9.1 s on VMware (#1980). After a tick, kgpu's look is as
/// timely as the waiter's.
const SPIN_POLL_NS: u64 = 1_000_000;
/// Spin hints between a polling waiter's looks, to leave the core's lock to others.
const SPIN_POLL_PAUSE: u32 = 64;
/// Initial context grace before catalogue warm-up. Resource creation does not extend it.
/// It also bounds how long a warm-up step is held for other requests (`WARM_QUIET_NS`).
const WARM_GRACE_NS: u64 = 20_000_000;
/// Quiet interval after other requests are sent or answered. Traffic between warm-up
/// steps also spaces their starts by at least `WARM_GRACE_NS` (#2103, #2111).
const WARM_QUIET_NS: u64 = 2_000_000;
static CORE: spin::Mutex<Option<Core>> = spin::Mutex::new(None);
#[cfg(target_arch = "x86_64")]
static NATIVE_STARTING: AtomicBool = AtomicBool::new(false);
/// Counts interrupts and the state changes waiters wait for; a waiter sleeps only while it
/// is unchanged.
static EVENTS: AtomicU64 = AtomicU64::new(0);
static WAITERS: WaitQueueHead = WaitQueueHead::new();
/// Counts sends, queued progress transfers and native worker handoffs. `kgpu`
/// blocks only while it is unchanged since kgpu chose its deadline: a send made after that
/// would otherwise wait for that deadline, because an SVGA3 device raises no interrupt and
/// only kgpu polls it for the answers; a queued transfer would wait for it too.
static SENT: AtomicU64 = AtomicU64::new(0);
static ISR: AtomicU64 = AtomicU64::new(0);
/// The control queue's notification address, and whether requests were queued since it
/// was last written: see [`ring_doorbell`].
static DOORBELL: AtomicU64 = AtomicU64::new(0);
static KICK: AtomicBool = AtomicBool::new(false);
/// The highest request number (`Device::made`) a completed doorbell write covered: the
/// requests up to it were published before the device was notified.
static RUNG: AtomicU64 = AtomicU64::new(0);
/// A configuration change was signalled: the device may have set DEVICE_NEEDS_RESET.
static CONFIG_CHANGED: AtomicBool = AtomicBool::new(false);
/// The level interrupt is masked until normal GPU work reads its ISR byte.
static IRQ_PENDING: AtomicBool = AtomicBool::new(false);
/// The control queue's interrupt (or the INTx line), and with MSI-X the configuration
/// change interrupt.
static INTID: AtomicU32 = AtomicU32::new(0);
static CONFIG_INTID: AtomicU32 = AtomicU32::new(0);
static REAPER: AtomicU64 = AtomicU64::new(0);
static REAPER_STARTING: AtomicBool = AtomicBool::new(false);

fn now_ns() -> u64 {
    crate::signal::monotonic_nanos()
}

fn with_core<R>(f: impl FnOnce(&mut Core) -> R) -> Option<R> {
    crate::per_cpu::preempt_disable();
    let (r, kick) = {
        let mut core = panic::lock(&CORE);
        let r = core.as_mut().map(f);
        // Claim this operation's notification before another CPU can enter the core, with
        // the requests made available so far, which the notification covers.
        let kick = KICK.swap(false, Ordering::AcqRel).then(|| {
            core.as_ref().and_then(|c| c.dev.as_ref()).and_then(|d| match d {
                Device::Virgl(d) => Some(d.made()),
                // SVGA submits command buffers directly, without a deferred doorbell.
                Device::Svga(_) => None,
                #[cfg(target_arch = "x86_64")]
                Device::Gk208(_) => None,
            })
        }).flatten();
        #[cfg(target_arch = "x86_64")]
        let retired_pins = core.as_mut().and_then(|c| c.retired_pins.take());
        #[cfg(target_arch = "x86_64")]
        let r = (r, retired_pins);
        (r, kick)
    };
    if let Some(made) = kick {
        ring_doorbell();
        RUNG.fetch_max(made, Ordering::AcqRel);
    }
    crate::per_cpu::preempt_enable();
    #[cfg(target_arch = "x86_64")]
    let (r, mut retired_pins) = r;
    // A pin's last Target can re-enter resource retirement. Drop it with neither
    // the core lock nor its preemption hold, also avoiding registry/core nesting.
    #[cfg(target_arch = "x86_64")]
    while let Some(mut batch) = retired_pins {
        retired_pins = batch.next.take();
        drop(batch);
    }
    r
}

/// Op 6's release of the GPU core's spare table capacity (`Core::release_spare`), under the
/// core lock. True with no core, which leaves no table to release. On x86-64 the DMA
/// ownership registry's spare room follows (`dma_owner::release_spare`), and the native
/// session's registry and upload rows (`gk208::release_spare`), each under its own lock
/// and not inside the core's.
pub fn release_table_spare() -> bool {
    let core = with_core(|c| c.release_spare()).unwrap_or(true);
    #[cfg(target_arch = "x86_64")]
    let owners = dma_owner::release_spare();
    #[cfg(not(target_arch = "x86_64"))]
    let owners = true;
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    let native = crate::gk208::release_spare();
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    let native = true;
    core && owners && native
}

/// The most resource rows `/proc/breenix/frames` lists; the rest count as `omitted`.
const CENSUS_ROWS: usize = 128;

/// Cold ownership metadata, without pumping requests or retiring sampling pins: the
/// resources' rows are copied under the core lock into `scratch` and written after it,
/// so the frames report takes no heap block (#3714).
pub(crate) fn write_ownership_census(
    text: &mut dyn core::fmt::Write,
    scratch: &mut crate::fs::procfs::report::Scratch<'_>,
) -> core::fmt::Result {
    crate::per_cpu::preempt_disable();
    let capacity = panic::lock(&CORE).as_ref().map_or(0, |c| c.resources.len().min(CENSUS_ROWS));
    crate::per_cpu::preempt_enable();
    let mut rows = scratch.rows(capacity);
    crate::per_cpu::preempt_disable();
    let counts = {
        let core = panic::lock(&CORE);
        core.as_ref().map(|c| {
            for (&id, r) in c.resources.iter() {
                if rows.is_full() {
                    break;
                }
                let handle = c.procs.get(&r.owner).and_then(|p| p.resources.iter()
                    .find_map(|(&handle, &resource)| (resource == id).then_some(handle))).unwrap_or(0);
                let sync_holds: usize = c.syncs.values().map(|s| s.holds.iter().filter(|&&rid| rid == id).count()).sum();
                let submit_holds: usize = c.subs.values().map(|s| s.held.iter().filter(|&&rid| rid == id).count()).sum();
                let display_holds = usize::from(c.display.holds.contains(&id))
                    + c.display.stack.iter().filter(|o| o.last.is_some_and(|b| b.id == id)).count();
                let context_holds: usize = c.contexts.values().map(|ctx|
                    usize::from(ctx.vertex_arena.as_ref().is_some_and(|a| a.id == id))
                    + ctx.private_scratch.iter().filter(|s| s.id == id).count()).sum();
                rows.push((id, r.owner, handle, c.procs.contains_key(&r.owner), r.backing.count(),
                    Arc::strong_count(&r.backing), r.holds, r.writers, r.dropped, r.reading, r.cpu_reading,
                    r.width, r.height, r.last.map_or(0, |last| last.ctx), r.window_owner_hold,
                    sync_holds, submit_holds, display_holds, context_holds, r.lost, r.invalid, r.epoch));
            }
            (c.resources.len(), c.contexts.len(), c.procs.len(), c.subs.len(), c.syncs.len(), c.canvas.len())
        })
    };
    crate::per_cpu::preempt_enable();
    let rows = rows.as_slice();
    writeln!(text, "gpu-core counts={counts:?} omitted={}",
        counts.map_or(0, |c| c.0.saturating_sub(rows.len())))?;
    for &(id, owner, handle, owner_present, pages, refs, holds, writers, dropped, reading, cpu_reading, width, height, ctx, window_hold, sync_holds, submit_holds, display_holds, context_holds, lost, invalid, epoch) in rows {
        writeln!(text, "gpu-core resource={id} owner={owner} handle={handle} owner_present={owner_present} pages={pages} backing_refs={refs} holds={holds} writers={writers} dropped={dropped} reading={reading} cpu_reading={cpu_reading} width={width} height={height} last_ctx={ctx} window_hold={window_hold} sync_holds={sync_holds} submit_holds={submit_holds} display_holds={display_holds} context_holds={context_holds} lost={lost} invalid={invalid} epoch={epoch}")?;
    }
    Ok(())
}

/// Notify the device of the requests [`Core::flush`] made available, after the core's lock
/// is released. The notification is an MMIO write, and a hypervisor may hold the writing
/// CPU until its device model accepts it; no thread waits for the lock meanwhile. The
/// requests' descriptors and ring index were published before `KICK` was set, and the
/// caller claimed that kick while still holding the core's lock.
fn ring_doorbell() {
    let _access = panic::Access::enter();
    let at = DOORBELL.load(Ordering::Acquire);
    if at != 0 {
        // SAFETY: the control queue's mapped notification address; queue 0.
        unsafe { core::ptr::write_volatile(at as *mut u16, 0) };
    }
}

/// Tell the waiters and `kgpu` that something changed. The waiters come off the queue
/// before they are woken, so no wake waits for the scheduler's lock while the queue's lock
/// is held with interrupts masked (section 1.16, #2003); `wait_event` publishes a wait
/// that this order cannot miss.
fn notify() {
    EVENTS.fetch_add(1, Ordering::AcqRel);
    let mut taken = [0u64; 8];
    loop {
        let n = WAITERS.take_waiters(&mut taken);
        for &tid in &taken[..n] {
            crate::task::scheduler::wake_waitqueue_thread(tid);
        }
        if n < taken.len() {
            break;
        }
    }
    wake_reaper();
}

/// Wake `kgpu` for work only it does: a reset, the catalogue's next warm-up step, or
/// sending the requests the device's answers made room for.
fn wake_reaper() {
    let tid = REAPER.load(Ordering::Acquire);
    if tid != 0 {
        crate::task::scheduler::wake_thread_any_context(tid);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CtxState {
    Creating,
    Live,
    Quarantined,
    Reset,
}

#[derive(Clone, Copy, Default)]
struct Totals {
    submissions: u64,
    draws: u64,
    instances: u64,
    area: u64,
    estimate: u64,
    readbacks: u64,
    ring_waits: u64,
    device_errors: u64,
    uploads_image: u64,
    uploads_fixture: u64,
}

struct Proc {
    contexts: Rows<u64, u32>,
    resources: Rows<u64, u32>,
    totals: Totals,
    /// Bytes charged to the process's GPU memory quota (`quota`): resource backing,
    /// staging, and `SUBMIT`'s copies and vertex storage while they are held.
    quota: Quota,
    creating: bool,
    /// One context initialized by window/claim setup for the next CONTEXT_CREATE.
    prepared_context: Option<u64>,
    #[cfg(target_arch = "x86_64")]
    framebuffer: Option<framebuffer::Pane>,
    /// `PRESENT`s whose flush completed OK (`/proc/breenix/stage-composites`).
    presents: u64,
}

struct Ctx {
    id: u32,
    owner: u64,
    /// The fence namespace: a BGL fence is `ns << 32 | n` for the context's `n`th
    /// submission.
    ns: u32,
    state: CtxState,
    dropped: bool,
    /// A submission is being prepared.
    busy: bool,
    device_alive: bool,
    /// VirGL reserves CTX_DESTROY and its receipt before sending CTX_CREATE.
    destroy: Option<(u64, dev::Retirement)>,
    issued: u32,
    done_upto: u32,
    early: Rows<u32, ()>,
    /// Fences that completed other than OK, with their status and the device's answer.
    outcomes: Rows<u32, (u32, u32)>,
    /// Submissions whose result has not reached callers, in fence order.
    inflight: VecDeque<u64>,
    totals: Totals,
    objects: encode::Objects,
    /// The SVGA3D DX backend's objects of this context.
    dx: svga::encode::Objects,
    vb: u32,
    vertex_arena: Option<VertexArena>,
    private_scratch: Vec<PrivateScratch>,
    scratch: u32,
    /// The 1x1 texture the warm-up's sampling draws read.
    scratch_texture: u32,
    /// Native one-pixel mask, destination snapshot and uploaded crossing inputs.
    #[cfg(target_arch = "x86_64")]
    native_warm_scratch: Option<NativeScratch>,
    /// Native PROBE routines whose actual draw release completed successfully.
    #[cfg(target_arch = "x86_64")]
    native_probe_mask: u32,
    /// The rendering pipelines whose warm-up step completed, one bit each
    /// (`warm_required` records the set this renderer prepares).
    warm: u32,
    /// Initial grace deadline; later resource creations do not postpone it.
    warm_after: u64,
    /// Warm-up steps the device refused in a row; two quarantine the context.
    warm_failures: u32,
    /// Private clear/copy contexts do not use the rendering catalogue.
    warm_catalogue: bool,
    /// Programs requested by this renderer, independent of device/backend.
    warm_required: u32,
    /// Device errors in a row, in fence order.
    errors_in_row: u32,
    /// Test point 31's fence-depth mode on this context.
    depth: Option<Depth>,
    /// The flush answers of completed `PRESENT`s by fence number, until their callers take
    /// them. Pending callers register before sending; interrupted callers unregister.
    flushes: present_answers::Answers,
}

struct PrivateScratch { id: u32, class: u32, accepted: bool }

struct VertexArena {
    id: u32,
    ready: bool,
    accepted: bool,
    ranges: vertex_arena::Ranges,
}

/// Only installed rendering pipelines participate in a context's warm-up.
fn catalogue_mask() -> u32 {
    encode::ALL_WARM
}

impl Ctx {
    /// An issued fence may complete behind an older fence, or leave a permanent error.
    /// Reserve for the whole unresolved suffix before admitting one more fence.
    fn reserve_fence(&mut self) -> Result<(), i64> {
        let unresolved = (self.issued - self.done_upto) as usize;
        self.early.try_reserve(unresolved.saturating_sub(self.early.len()) + 1).map_err(|_| ENOMEM)?;
        self.outcomes.try_reserve(unresolved + 1).map_err(|_| ENOMEM)?;
        Ok(())
    }

    /// Programs whose warm-up completed: two per warmed rendering pipeline, and each
    /// `probe_int` routine's pair from its first PROBE.
    fn warmed(&self) -> u32 {
        #[cfg(target_arch = "x86_64")]
        if dev::backend() == abi::backend::GK208 {
            return 2 * (self.warm.count_ones() + self.native_probe_mask.count_ones());
        }
        2 * self.warm.count_ones() + if dev::is_svga() { self.dx.probe_programs() } else { self.objects.probe_programs() }
    }
}

/// The catalogue warm-up step on the device: one pipeline of one context, its requests not
/// yet returned, and whether the device refused any of them or a reset ended one.
struct WarmStep {
    ctx: u32,
    pipeline: u32,
    left: u32,
    refused: bool,
    lost: bool,
}

/// Test point 31's fence-depth mode: how many more submissions to keep, and the ones kept.
struct Depth {
    left: u32,
    kept: [Option<u64>; limits::IN_FLIGHT],
}

#[cfg(target_arch = "x86_64")]
struct RetiredPins {
    _pins: Vec<Arc<crate::window::present::Pin>>,
    next: Option<Box<Self>>,
}

struct Sub {
    deliberate_error: bool,
    ctx: u32,
    n: u32,
    fence: u64,
    /// Actual native fence, set by its verified completion before publication.
    native_fence: u64,
    /// When `SUBMIT` handed it to the device's queue; the watchdog's clock.
    sent_ns: Option<u64>,
    /// Latest returned chunk; short probes for refills do not move the watchdog.
    progress_ns: Option<u64>,
    error: Option<u32>,
    mismatch: Option<u32>,
    /// Its requests the device or the backlog still holds.
    requests: u32,
    /// Its result has reached callers.
    published: bool,
    /// The render result, retained until its requests end and any fence-depth hold is
    /// released. The native producer fence identifies the render request.
    result: Option<(u32, u32)>,
    writer: Option<Arc<window_targets::Writer>>,
    written: Vec<u32>,
    whole: Vec<u32>,
    /// Resources it holds until the device has returned its requests and its result has
    /// reached callers, or a confirmed reset has ended them.
    held: Vec<u32>,
    /// Native sampling excludes these fronts from the window's writable pool
    /// through device completion and fence publication, independently of callers.
    #[cfg(target_arch = "x86_64")]
    sampled: Option<Box<RetiredPins>>,
    /// A `PRESENT`'s bind and flush rather than a `SUBMIT`.
    present: Option<display::Presenting>,
    /// The charge for its translated device chunks, released when it retires.
    _charge: Option<alloc::sync::Arc<Charge>>,
    #[cfg(target_arch = "x86_64")]
    _native_scratch: Option<NativeScratch>,
    #[cfg(target_arch = "x86_64")]
    native_probe_mask: u32,
}

/// A synchronous request a thread waits on.
struct SyncReq {
    /// The device context it runs in, 0 for none.
    ctx: u32,
    sent_ns: Option<u64>,
    /// Texture upload and expected fence; completion accounting survives an interrupted waiter.
    upload: Option<(u32, u64)>,
    /// Internal resource creation; its acknowledgement survives a killed waiter.
    created: Option<u32>,
    /// Resources it holds until the device returns it.
    holds: Vec<u32>,
    /// The resources whose `reading` mark the request keeps if its waiter leaves: a
    /// readback's target, and the resource its transfer names when that is another.
    reading: Vec<u32>,
    /// The watchdog or a reset has failed its wait.
    failed: bool,
    /// Why: `fence_status::DEVICE_HUNG` (the watchdog) or `DEVICE_RESET` (a reset decided
    /// while it was outstanding, whether the reset then completed or failed).
    why: u32,
    /// A request of the warm-up step, with its fence: its answer goes to the step.
    warm: Option<u64>,
}

#[derive(Clone, Copy)]
struct LastWrite {
    ctx: u32,
    device_ctx: Option<u32>,
    fence: u64,
    serial: u64,
    answer: u32,
    /// The command answered: SUBMIT_3D for a submission, TRANSFER_TO_HOST_3D for an upload.
    kind: u32,
}

struct Res {
    owner: u64,
    kind: u32,
    /// Creation intent; only these targets have the device's SCANOUT bind.
    scanout: bool,
    format: u32,
    width: u32,
    height: u32,
    size: u64,
    pitch: u32,
    backing: Arc<Pages>,
    /// VirGL reserves the command and its receipt before creating the device resource.
    unref: Option<(u64, dev::Retirement)>,
    /// The reset epoch it was created in.
    epoch: u64,
    generation: u64,
    last: Option<LastWrite>,
    /// Admission identities survive translation, completion publication and sealing.
    accepted: Vec<Arc<window_targets::Writer>>,
    writers: u32,
    invalid: bool,
    invalidated_by: u64,
    deliberate_invalidation: u64,
    dropped: bool,
    holds: u32,
    /// The independent hold owned by a window Target, until its destructor runs.
    window_owner_hold: bool,
    lost: bool,
    reading: bool,
    /// The CPU-side owner of this exclusion; device requests may outlive it.
    cpu_reading: bool,
    /// The context of a queued progress transfer reading this target. It excludes CPU
    /// access only; GPU writes of any context may follow it.
    progress_context: Option<u32>,
    window_sealed: bool,
    /// The kernel screen's context this resource is attached to for observing it as a
    /// retained binding (`screen::observation_context`), or 0.
    observed_in: u32,
    /// The window composition whose transport wrote this scanout target, with the
    /// generation that write produced; a later write of the target ends it.
    composition: Option<Arc<Composition>>,
    /// Native destination snapshots live with the target, not a submission.
    #[cfg(target_arch = "x86_64")]
    native_blend_scratch: Vec<Arc<NativeScratch>>,
}

/// A composition's provenance, kept on the scanout target with the generation its transport
/// produced: the composite serial and, in stacking order, each window's id, commit, native
/// render fence and sampled target generation (record v2 offsets 176, 196 and 200).
struct Composition {
    pub generation: u64,
    pub serial: u64,
    pub windows: Vec<[u64; 4]>,
}

/// Retain the device error without allocating or copying its static detail.
#[derive(Clone, Copy)]
pub(crate) enum CoreFailure {
    Device(&'static str),
    #[cfg(all(target_arch = "x86_64", not(feature = "gt710_clock_probe")))]
    Clock { prefix: &'static str, detail: &'static str },
}

impl CoreFailure {
    fn parts(self) -> (&'static str, &'static str) {
        match self {
            Self::Device(detail) => ("", detail),
            #[cfg(all(target_arch = "x86_64", not(feature = "gt710_clock_probe")))]
            Self::Clock { prefix, detail } => (prefix, detail),
        }
    }
}

impl From<&'static str> for CoreFailure {
    fn from(detail: &'static str) -> Self {
        Self::Device(detail)
    }
}

impl core::fmt::Display for CoreFailure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let (prefix, detail) = self.parts();
        f.write_str(prefix)?;
        f.write_str(detail)
    }
}

struct Core {
    dev: Option<Device>,
    display: display::State,
    /// The control queue's size, kept while the device is out for a reset.
    queue_size: usize,
    /// A device with an unconfirmed reset. Its queued requests remain in backlog.
    wedged: Option<Device>,
    status: u32,
    reason: CoreFailure,
    /// Each profile capability the device has, indexed by capability id.
    have: [bool; capability::LAST as usize + 1],
    caps: abi::Caps,
    procs: Rows<u64, Proc>,
    contexts: Rows<u32, Ctx>,
    resources: Rows<u32, Res>,
    subs: Rows<u64, Sub>,
    syncs: Rows<u64, SyncReq>,
    /// Pending or completed answers for callers that are still waiting.
    done: Rows<u64, Option<Done>>,
    /// Requests not yet in the control queue, in order, with the reset epoch they were
    /// queued in.
    backlog: VecDeque<(u64, Request)>,
    /// Unused retirement reservations for virtual resources and contexts. The backlog's free capacity
    /// covers these slots even when ordinary requests are admitted.
    retirement_slots: usize,
    /// Counts reset decisions.
    epoch: u64,
    next_ctx: u32,
    next_res: u32,
    next_serial: u64,
    next_fence: u64,
    next_ns: u32,
    next_obs: u64,
    /// The sequence handles are drawn from (`handle`).
    handle_seq: u64,
    key: u64,
    stalled: bool,
    quarantined_at: Option<u64>,
    last_progress: u64,
    reset_wanted: bool,
    resetting: bool,
    /// The one catalogue warm-up step the device has, if any.
    warm_step: Option<WarmStep>,
    /// When a request other than a warm-up step's was last sent or answered.
    traffic_ns: u64,
    /// Start of the last warm-up step, to space steps interrupted by other traffic.
    warm_started_ns: Option<u64>,
    /// Since when the next warm-up step has been held for that traffic.
    warm_held: Option<u64>,
    /// The watchdog's accounts of the requests it failed, for `kgpu` to post, and how
    /// many found no room.
    hung: [Option<Hung>; HUNG_KEPT],
    hung_dropped: u32,
    /// The console's holds off the kernel screen's backing that interrupted observations
    /// left, each with its resource, kept until no transfer reads that resource: the device
    /// answered each, or a confirmed reset ended them (`end_reading`).
    canvas: Vec<(u32, crate::console::CanvasHold)>,
    /// Completed native sampling pins, dropped outside the core/registry locks.
    #[cfg(target_arch = "x86_64")]
    retired_pins: Option<Box<RetiredPins>>,
}

// ---------------------------------------------------------------------------------------
// Initialisation and the profile.

/// Find and initialise the virtio-gpu PCI device (QEMU's virtio-gpu-gl-pci, or Parallels'
/// virtio-gpu when the launcher selects the core), read its profile, and route its
/// interrupts. Called once from driver initialisation; an absent or failing device leaves
/// a core that refuses its ops naming why.
pub fn init() {
    let mut core = Core::empty();
    #[cfg(target_arch = "aarch64")]
    match virgl::Device::probe() {
        Ok(dev) => {
            core.profile(&dev);
            crate::serial_println!(
                "[gpu] virtio-gpu-gl: features={:#x} capsets={:?} chosen={:?} scanouts={} status={} {}",
                dev.info.features,
                dev.info.capset_ids,
                dev.info.capset.as_ref().map(|c| (c.0, c.1, c.2.len())),
                dev.info.num_scanouts,
                core.status,
                core.reason
            );
            if let Some((_, _, bytes)) = dev.info.capset.as_ref() {
                let rd = |o: usize| bytes.get(o..o + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                crate::serial_println!(
                    "[gpu] capset glsl={} caps={:#x} caps2={:#x} max2d={} renderer={:?}",
                    rd(wire::caps::GLSL_LEVEL),
                    rd(wire::caps::CAPABILITY_BITS),
                    rd(wire::caps::CAPABILITY_BITS_V2),
                    rd(wire::caps::MAX_TEXTURE_2D_SIZE),
                    core::str::from_utf8(&core.caps.renderer).unwrap_or("").trim_end_matches('\0')
                );
            }
            DOORBELL.store(dev.doorbell(), Ordering::Release);
            arch::configure_irq(&dev);
            core.queue_size = dev.queue_size();
            core.dev = Some(Device::Virgl(dev));
        }
        Err(e) => {
            core.status = abi::status::NO_DEVICE;
            core.reason = e.into();
            crate::serial_println!("[gpu] no GPU core device: {}", e);
        }
    }
    let counter = arch::counter();
    core.key = counter ^ 0x9E37_79B9_7F4A_7C15;
    *CORE.lock() = Some(core);
    #[cfg(target_arch = "aarch64")]
    compose::register();
    #[cfg(any(feature = "capture_panic_oracle", feature = "gpu_fault_acceptance"))]
    panic::initialized();
}

/// Install the native owner only after hardware startup and channel receipts.
#[cfg(target_arch = "x86_64")]
pub(crate) fn install_native(device: crate::gk208::adapter::Device, modes: Vec<abi::Mode>) -> Result<(), &'static str> {
    let mut retained = Some(device);
    let result = (|| {
        let device = retained.as_ref().unwrap();
        let caps = device.caps();
        if device.needs_reset() || caps.backend != abi::backend::GK208 {
            return Err("native core lacks live class evidence");
        }
        if caps.status == abi::status::MISSING_CAPABILITY {
            // Installation needs the live engine and class evidence. The first
            // unprobed format/profile capability is reported by CAPS/admission.
            if matches!(caps.missing, capability::FEATURE_3D | capability::CAPABILITY_SET) {
                return Err(capability::name(caps.missing));
            }
        } else if caps.status != abi::status::ADMITTED {
            return Err("native core capability state invalid");
        }
        let surface = crate::gk208::console_surface().ok_or("native console surface absent")?;
        native_console_backing(&surface)?;
        let queue_size = device.queue_size();
        with_core(|core| {
            if core.dev.is_some() { return Err("GPU core already has a device"); }
            core.queue_size = queue_size;
            core.display.modes = modes.into();
            core.status = caps.status;
            core.caps = caps;
            core.dev = Some(Device::Gk208(retained.take().unwrap()));
            Ok(())
        }).unwrap_or(Err("GPU core not initialized"))
    })();
    // Admission probes have already bound this channel. An installation error
    // is not a DMA drain, so retain its pages just like probe failure does.
    if let Some(device) = retained { core::mem::forget(device); }
    if result.is_ok() {
        compose::register();
        crate::console::request_repaint();
    }
    result
}

/// Apply the capability control through shared admission while the early boot
/// probe still owns the channel. This does not alter the userspace control latch
/// or install a device whose format/profile probes have not run yet.
#[cfg(all(target_arch = "x86_64", any(feature = "testing", feature = "gt710_core_probe")))]
pub(crate) fn probe_native_admission(device: &Device, masked: bool) -> Result<(), (u32, u32)> {
    Core::empty().admission_on(Some(device), |point, target| {
        (masked && point == test_point::MASK_CAPABILITY && target == 0)
            .then_some(u64::from(capability::FEATURE_3D))
    })
}

/// Retain measured capability facts after a testing probe, without retaining its
/// channel. This snapshot can only refuse admission until native installation.
#[cfg(all(target_arch = "x86_64", any(feature = "testing", feature = "gt710_core_probe")))]
pub(crate) fn record_native_refusal(caps: abi::Caps) {
    if caps.backend != abi::backend::GK208 || caps.status != abi::status::MISSING_CAPABILITY
        || caps.missing != capability::BGRA_RENDER || caps.capability_origin(caps.missing) != 0 {
        return;
    }
    if let Some(core) = CORE.lock().as_mut() {
        if core.dev.is_none() && core.status == abi::status::NO_DEVICE {
            core.status = caps.status;
            core.caps = caps;
        }
    }
}

/// Find and initialise VMware's SVGA3 device for the SVGA3D DX backend, read its profile
/// from the device-capability entries, and take its programs. The device raises no
/// interrupt this kernel can take, so `kgpu` polls it while work is outstanding. An absent
/// or failing device leaves a core that refuses its ops, naming why.
#[cfg(target_arch = "aarch64")]
pub fn init_vmware() {
    console::retire_firmware();
    let mut core = Core::empty();
    dev::select_svga();
    match svga::Device::probe() {
        Ok(device) => {
            core.profile_svga(&device);
            crate::serial_println!(
                "[gpu] SVGA3D DX: dx={:#x} bgra={:#x} rgba={:#x} r8={:#x} max={}x{} screen={}x{} contexts={} surfaces={} status={} {}",
                device.profile.dx, device.profile.bgra, device.profile.rgba, device.profile.r8,
                device.profile.width, device.profile.height, device.profile.screen_width, device.profile.screen_height,
                device.profile.contexts, device.profile.surfaces, core.status, core.reason
            );
            core.queue_size = device.queue_size();
            core.dev = Some(Device::Svga(device));
        }
        Err(error) => {
            crate::serial_println!("[gpu] SVGA3 initialization refused: {:?}", error);
            match error {
                svga::Error::NoDevice => {
                    core.status = abi::status::NO_DEVICE;
                    core.reason = "no SVGA3 PCI device".into();
                }
                svga::Error::Missing(id) => {
                    core.status = abi::status::MISSING_CAPABILITY;
                    core.caps.missing = id;
                    core.reason = capability::name(id).into();
                }
                svga::Error::Unsupported(what) => {
                    core.status = abi::status::DEVICE_FAILED;
                    core.reason = what.into();
                }
                _ => {
                    core.status = abi::status::DEVICE_FAILED;
                    core.reason = "SVGA3 initialization failed".into();
                }
            }
        }
    }
    let counter = arch::counter();
    core.key = counter ^ 0x9E37_79B9_7F4A_7C15;
    *CORE.lock() = Some(core);
    #[cfg(target_arch = "aarch64")]
    compose::register();
}

impl Core {
    #[cfg(target_arch = "x86_64")]
    fn trace_admission(&self, id: u32, reason: usize, trace: Option<&SubmitTrace>) {
        let Some(t) = trace else { return; };
        let serial = self.contexts.get(&id).and_then(|ctx| ctx.inflight.front()).copied().unwrap_or(0);
        let sequence = match self.dev.as_ref() {
            Some(dev::Device::Gk208(d)) => d.waiting_slot(serial), _ => None,
        };
        let bucket = if reason == 4 { sequence.map(|(_,slot)| slot).unwrap_or(4) } else { reason };
        t.wait_on(Some((bucket, serial, u64::from(sequence.map(|(n,_)|n).unwrap_or(0)))));
    }

    fn empty() -> Core {
        let mut caps = abi::Caps::ZERO;
        caps.version = 1;
        caps.size = core::mem::size_of::<abi::Caps>() as u32;
        caps.catalogue_version = abi::CATALOGUE_VERSION;
        Core {
            dev: None,
            display: display::State::new(),
            queue_size: 0,
            wedged: None,
            status: abi::status::NO_DEVICE,
            reason: "no GPU core backend".into(),
            have: [false; capability::LAST as usize + 1],
            caps,
            procs: Rows::new(),
            contexts: Rows::new(),
            resources: Rows::new(),
            subs: Rows::new(),
            syncs: Rows::new(),
            done: Rows::new(),
            backlog: VecDeque::new(),
            retirement_slots: 0,
            epoch: 0,
            next_ctx: 1,
            next_res: 0x100,
            next_serial: 1,
            next_fence: 1,
            next_ns: 1,
            next_obs: 1,
            handle_seq: 0,
            key: 0,
            stalled: false,
            quarantined_at: None,
            last_progress: 0,
            reset_wanted: false,
            resetting: false,
            warm_step: None,
            traffic_ns: 0,
            warm_started_ns: None,
            warm_held: None,
            hung: [None; HUNG_KEPT],
            hung_dropped: 0,
            canvas: Vec::new(),
            #[cfg(target_arch = "x86_64")]
            retired_pins: None,
        }
    }

    /// Read the profile from the device's capability set (`docs/gui/gpu.md` section 1.5,
    /// item 8) into the CAPS record and the capability table.
    #[cfg(target_arch = "aarch64")]
    fn profile(&mut self, dev: &virgl::Device) {
        let c = &mut self.caps;
        c.backend = abi::backend::VIRGL;
        if dev.info.features & wire::F_VIRGL != 0 {
            c.features |= abi::feature::VIRGL;
        }
        if dev.info.features & wire::F_VERSION_1 != 0 {
            c.features |= abi::feature::VERSION_1;
        }
        c.capset_count = dev.info.capset_ids.len() as u32;
        for (slot, id) in c.capset_ids.iter_mut().zip(dev.info.capset_ids.iter()) {
            *slot = *id;
        }
        c.scanout_count = dev.info.num_scanouts;
        for (slot, s) in c.scanouts.iter_mut().zip(dev.info.scanouts.iter()) {
            *slot = abi::ScanoutInfo { enabled: s.enabled as u32, width: s.width, height: s.height, reserved: 0 };
        }
        c.pipelines = (1 << abi::pipeline::COUNT) - 1;
        self.have[capability::FEATURE_3D as usize] = c.features & abi::feature::VIRGL != 0;
        let empty = Vec::new();
        let bytes = dev.info.capset.as_ref().map_or(&empty, |s| &s.2);
        let rd = |o: usize| bytes.get(o..o + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let bit = |mask: usize, f: u32| rd(mask + 4 * (f as usize / 32)) >> (f % 32) & 1 == 1;
        if let Some((id, ver, b)) = dev.info.capset.as_ref() {
            c.capset_id = *id;
            c.capset_version = *ver;
            self.have[capability::CAPABILITY_SET as usize] = b.len() >= wire::caps::V1_SIZE;
        }
        let formats = [
            (format::B8G8R8A8, wire::format::B8G8R8A8_UNORM),
            (format::R8G8B8A8, wire::format::R8G8B8A8_UNORM),
            (format::R8, wire::format::R8_UNORM),
        ];
        for (i, (bgl, vf)) in formats.iter().enumerate() {
            let mut flags = 0;
            if bit(wire::caps::SAMPLER_MASK, *vf) {
                flags |= abi::format_flag::SAMPLE;
            }
            if bit(wire::caps::RENDER_MASK, *vf) {
                flags |= abi::format_flag::RENDER;
            }
            c.formats[i] = abi::FormatCaps { format: *bgl, flags };
        }
        let f = |i: usize, flag: u32| c.formats[i].flags & flag != 0;
        self.have[capability::BGRA_RENDER as usize] = f(0, abi::format_flag::RENDER);
        self.have[capability::BGRA_SAMPLE as usize] = f(0, abi::format_flag::SAMPLE);
        self.have[capability::RGBA_RENDER as usize] = f(1, abi::format_flag::RENDER);
        self.have[capability::RGBA_SAMPLE as usize] = f(1, abi::format_flag::SAMPLE);
        self.have[capability::R8_SAMPLE as usize] = f(2, abi::format_flag::SAMPLE);
        // The set's shading-language level is the level the device offers its guest (a
        // GLES-backed host reports it on the same scale). Integer types and operations and
        // integer-addressed texel fetch arrive with GLSL 1.30 (the Khronos OpenGL Shading
        // Language 1.30 specification, sections 4.1.3 and 8.7).
        let glsl = rd(wire::caps::GLSL_LEVEL);
        let integer = glsl >= 130;
        c.shading_level = glsl;
        if integer {
            c.profile |= abi::profile::INTEGER_OPS | abi::profile::TEXEL_FETCH;
        }
        // RESOURCE_COPY_REGION is a base command of the VirGL protocol, which every VirGL
        // capability set describes; no capability bit gates it.
        if self.have[capability::CAPABILITY_SET as usize] {
            c.profile |= abi::profile::REGION_COPY;
        }
        self.have[capability::INTEGER_OPS as usize] = integer;
        self.have[capability::TEXEL_FETCH as usize] = integer;
        self.have[capability::REGION_COPY as usize] = c.profile & abi::profile::REGION_COPY != 0;
        let max2d = if bytes.len() >= wire::caps::MAX_TEXTURE_2D_SIZE + 4 { rd(wire::caps::MAX_TEXTURE_2D_SIZE) } else { 0 };
        let side = max2d.min(limits::SIDE);
        c.max_width = side;
        c.max_height = side;
        self.have[capability::TARGET_SIZE as usize] = side >= 2560;
        if bytes.len() >= wire::caps::RENDERER + wire::caps::RENDERER_LEN {
            c.renderer.copy_from_slice(&bytes[wire::caps::RENDERER..wire::caps::RENDERER + wire::caps::RENDERER_LEN]);
            // Keep the record's string NUL-padded after its first NUL.
            if let Some(nul) = c.renderer.iter().position(|&b| b == 0) {
                c.renderer[nul..].fill(0);
            }
        }
        self.status = abi::status::ADMITTED;
        self.reason = "".into();
        if let Some(missing) = self.first_missing(None) {
            self.status = abi::status::MISSING_CAPABILITY;
            self.reason = capability::name(missing).into();
        }
    }

    /// Read the profile from the SVGA3 device-capability entries (section 1.6.3, item 1)
    /// into the CAPS record and the capability table. The device has no capability set of
    /// VirGL's kind: its capability entries are the set the profile is read from, recorded
    /// as set 1 version 1, and its renderer string is empty.
    #[cfg(target_arch = "aarch64")]
    fn profile_svga(&mut self, dev: &svga::Device) {
        use svga::wire::cap::{RENDER, SAMPLE, SUPPORTED};
        let p = dev.profile;
        let c = &mut self.caps;
        c.backend = abi::backend::SVGA3D_DX;
        if p.dx != 0 {
            c.features |= abi::feature::DX_CONTEXT;
        }
        c.capset_id = 1;
        c.capset_version = 1;
        c.capset_count = 1;
        c.capset_ids[0] = 1;
        c.scanout_count = 1;
        let (width, height) = dev.scanout_size();
        c.scanouts[0] = abi::ScanoutInfo { enabled: u32::from(width != 0 && height != 0), width, height, reserved: 0 };
        c.pipelines = (1 << abi::pipeline::COUNT) - 1;
        let flags = |v: u32| {
            let mut f = 0;
            if v & (SUPPORTED | SAMPLE) == SUPPORTED | SAMPLE {
                f |= abi::format_flag::SAMPLE;
            }
            if v & (SUPPORTED | RENDER) == SUPPORTED | RENDER {
                f |= abi::format_flag::RENDER;
            }
            f
        };
        c.formats = [
            abi::FormatCaps { format: format::B8G8R8A8, flags: flags(p.bgra) },
            abi::FormatCaps { format: format::R8G8B8A8, flags: flags(p.rgba) },
            abi::FormatCaps { format: format::R8, flags: flags(p.r8) },
        ];
        // DX contexts run shader model 4 programs, whose integer instructions, integer texel
        // load (`ld`) and region copies (`DX_PRED_COPY_REGION`) the profile uses; the level
        // reported is the shader model, 40.
        c.profile = abi::profile::INTEGER_OPS | abi::profile::TEXEL_FETCH | abi::profile::REGION_COPY;
        c.shading_level = 40;
        let side = p.width.min(p.height).min(limits::SIDE);
        c.max_width = side;
        c.max_height = side;
        let f = |i: usize, flag: u32| c.formats[i].flags & flag != 0;
        self.have[capability::FEATURE_3D as usize] = p.dx != 0;
        self.have[capability::CAPABILITY_SET as usize] = true;
        self.have[capability::BGRA_RENDER as usize] = f(0, abi::format_flag::RENDER);
        self.have[capability::BGRA_SAMPLE as usize] = f(0, abi::format_flag::SAMPLE);
        self.have[capability::RGBA_RENDER as usize] = f(1, abi::format_flag::RENDER);
        self.have[capability::RGBA_SAMPLE as usize] = f(1, abi::format_flag::SAMPLE);
        self.have[capability::R8_SAMPLE as usize] = f(2, abi::format_flag::SAMPLE);
        self.have[capability::INTEGER_OPS as usize] = true;
        self.have[capability::TEXEL_FETCH as usize] = true;
        self.have[capability::REGION_COPY as usize] = true;
        self.have[capability::TARGET_SIZE as usize] = side >= 2560;
        self.status = abi::status::ADMITTED;
        self.reason = "".into();
        if let Some(missing) = self.first_missing(None) {
            self.status = abi::status::MISSING_CAPABILITY;
            self.reason = capability::name(missing).into();
        }
    }

    /// The first profile capability the device lacks, with `masked` treated as absent.
    fn first_missing(&self, masked: Option<u32>) -> Option<u32> {
        (1..=capability::LAST).find(|&id| !self.have[id as usize] || masked == Some(id))
    }

    /// Whether ops may run, and if not, the status and the missing capability. Test point
    /// 23 (`mask-capability`) is one-shot: the next admission decision counts the
    /// capability its parameter names as absent, so that op fails naming it
    /// (`device/missing-capability-fails`), and the decision after it sees the device's
    /// real capabilities.
    fn admission(&self) -> Result<(), (u32, u32)> {
        self.admission_on(self.dev.as_ref(), crate::test_control::take)
    }

    /// The boot probe borrows its device and supplies a scoped one-shot at the
    /// same take point; ordinary admissions use the suite-latched control table.
    fn admission_on(&self, device: Option<&Device>,
        take: impl FnOnce(u32, u64) -> Option<u64>,
    ) -> Result<(), (u32, u32)> {
        if device.is_none() && !self.resetting {
            return Err((if self.status == abi::status::ADMITTED { abi::status::DEVICE_FAILED } else { self.status },
                if self.status == abi::status::MISSING_CAPABILITY { self.caps.missing } else { 0 }));
        }
        let masked = take(test_point::MASK_CAPABILITY, 0)
            .map(|p| p as u32)
            .filter(|&c| (1..=capability::LAST).contains(&c));
        #[cfg(target_arch = "x86_64")]
        if let Some(Device::Gk208(device)) = device {
            return device.admission(masked);
        }
        // The worker borrows the native device during recovery. Its saved
        // admitted profile keeps concurrent callers from seeing Core::empty's
        // virtual capability bits; a failed recovery clears resetting instead.
        #[cfg(target_arch = "x86_64")]
        if device.is_none() && self.resetting && self.caps.backend == abi::backend::GK208
            && self.caps.status == abi::status::ADMITTED {
            return masked.map_or(Ok(()), |missing| Err((abi::status::MISSING_CAPABILITY, missing)));
        }
        match self.first_missing(masked) {
            Some(missing) => Err((abi::status::MISSING_CAPABILITY, missing)),
            None => Ok(()),
        }
    }

    fn caps_record(&self) -> abi::Caps {
        let mut c = self.caps;
        #[cfg(target_arch = "x86_64")]
        if let Some(Device::Gk208(device)) = &self.dev { c = device.caps(); }
        c.status = abi::status::ADMITTED;
        c.missing = capability::NONE;
        c.reason = [0; 64];
        if let Err((status, missing)) = self.admission() {
            c.status = status;
            c.missing = missing;
            let (prefix, detail) = if status == abi::status::MISSING_CAPABILITY {
                ("missing ", capability::name(missing))
            } else {
                self.reason.parts()
            };
            // The ABI reserves the last byte for the terminator.
            let first = prefix.len().min(63);
            let rest = detail.len().min(63 - first);
            c.reason[..first].copy_from_slice(&prefix.as_bytes()[..first]);
            c.reason[first..first + rest].copy_from_slice(&detail.as_bytes()[..rest]);
        }
        c
    }

    // -----------------------------------------------------------------------------------
    // Identity.

    fn serial(&mut self) -> u64 {
        let s = self.next_serial;
        self.next_serial += 1;
        s
    }

    /// Reserve a completion identity before preparation. VirGL assigns its native
    /// wire fence separately when the request enters the device queue.
    fn device_fence(&mut self) -> u64 {
        let f = self.next_fence;
        self.next_fence += 1;
        f
    }

    /// A new handle for process `tgid`, unique among its handles, whose top byte is neither
    /// 0x00 nor 0xFF: no handle has the form of an address (section 1.16). The sequence it is
    /// drawn from is the core's, so a process's handles after an exec, which starts its GPU
    /// state again, are not the ones it held before.
    fn handle(&mut self) -> u64 {
        let key = self.key;
        loop {
            self.handle_seq += 1;
            let seq = self.handle_seq;
            // Odd multiplication and the xor/multiply mix form a permutation.
            // One global sequence makes resource/context/snapshot/alias values unique
            // across processes without retaining an unbounded tombstone table.

            let mut z = key ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            let top = z >> 56;
            if top != 0 && top != 0xFF {
                return z;
            }
        }
    }

    fn insert_res(&mut self, id: u32, r: Res, unref: Option<dev::Retirement>) -> Result<(), i64> {
        self.insert_resources([(id, r, unref)])
    }

    /// Reserve the backlog space for this batch before publishing its resources.
    fn insert_resources<const N: usize>(&mut self, resources: [(u32, Res, Option<dev::Retirement>); N]) -> Result<(), i64> {
        self.resources.try_reserve(N).map_err(|_| ENOMEM)?;
        let slots = resources.iter().filter(|(_, _, unref)| unref.is_some()).count();
        if slots != 0 {
            self.reserve_backlog(slots)?;
            self.syncs.try_reserve(slots).map_err(|_| ENOMEM)?;
            self.retirement_slots += slots;
        }
        for (id, mut r, unref) in resources {
            if let Some(req) = unref {
                let serial = self.serial();
                self.background_receipt(serial);
                r.unref = Some((serial, req));
            }
            #[cfg(target_arch = "x86_64")]
            r.backing.identify("core-resource", id, 0);
            if self.resources.insert_reserved(id, r).is_none() {
                gauge(&GPU_RESOURCES, 1);
            }
        }
        Ok(())
    }

    fn insert_ctx(&mut self, id: u32, x: Ctx) {
        if self.contexts.insert_reserved(id, x).is_none() {
            gauge(&GPU_CONTEXTS, 1);
        }
    }

    fn create_proc(&mut self, tgid: u64) -> Result<&mut Proc, i64> {
        if !self.procs.contains_key(&tgid) {
            let quota = Arc::try_new(quota::Counts::default()).map_err(|_| ENOMEM)?;
            self.procs.try_insert(tgid, Proc {
                contexts: Rows::new(),
                resources: Rows::new(),
                totals: Totals::default(),
                quota,
                creating: false,
                prepared_context: None,
                #[cfg(target_arch = "x86_64")]
                framebuffer: None,
                presents: 0,
            }).map_err(|_| ENOMEM)?;
        }
        self.procs.get_mut(&tgid).ok_or(EIO)
    }

    fn reserve_handle(&mut self, tgid: u64) -> Result<(), i64> {
        let p = self.procs.get_mut(&tgid).ok_or(EIO)?;
        if p.resources.len() >= RESOURCE_QUOTA {
            return Err(EAGAIN);
        }
        p.resources.try_reserve(1).map_err(|_| ENOMEM)
    }

    fn ctx_of(&self, tgid: u64, handle: u64) -> Option<u32> {
        self.procs.get(&tgid)?.contexts.get(&handle).copied()
    }

    fn res_of(&self, tgid: u64, handle: u64) -> Option<u32> {
        self.procs.get(&tgid)?.resources.get(&handle).copied()
    }

    // -----------------------------------------------------------------------------------
    // Requests.

    /// Keep admission of ordinary work from using space reserved for retirement.
    fn reserve_backlog(&mut self, count: usize) -> Result<(), i64> {
        let extra = self.retirement_slots.checked_add(count).ok_or(ENOMEM)?;
        self.backlog.try_reserve(extra).map_err(|_| ENOMEM)
    }

    /// Op 6 (RELEASE_CACHES): give back the capacity a peak left in the core's tables, so a
    /// suite's memory readings count the rows the core holds, not its busiest moment between
    /// them (DEV-144(2)(b)). Each table keeps room for its rows, and the backlog for its rows
    /// and the retirement slots it promised, which a retirement queues without reserving.
    ///
    /// Only these tables: each reservation of one is used in the core-lock hold that made it
    /// (`insert_resources`, `queue_sync`, the context and submission paths, `background`), so
    /// with the lock held none is outstanding. A process's handle tables and a context's
    /// fence tables are reserved in one hold and filled in a later one, and keep theirs.
    ///
    /// False when a smaller allocation fails: what moved stays moved, the rest keeps its
    /// memory, every row stays, and the release is incomplete.
    fn release_spare(&mut self) -> bool {
        let tables = [
            self.procs.release_spare(),
            self.contexts.release_spare(),
            self.resources.release_spare(),
            self.subs.release_spare(),
            self.syncs.release_spare(),
            self.done.release_spare(),
        ];
        let keep = self.backlog.len() + self.retirement_slots;
        let backlog = self.backlog.capacity() <= keep || {
            let mut exact = VecDeque::new();
            let reserved = exact.try_reserve_exact(keep).is_ok();
            if reserved {
                exact.extend(self.backlog.drain(..));
                self.backlog = exact;
            }
            reserved
        };
        tables.iter().all(|&released| released) && backlog
    }

    /// Whether a request can be queued: a device is up or coming back from a reset, and
    /// the request's chain fits its control queue.
    fn can_queue(&self, req: &Request) -> bool {
        (self.dev.is_some() || self.resetting) && req.segment_count() <= self.queue_size
    }

    /// Move queued requests into the control queue, in order, while they fit; nothing
    /// more once a device fault has asked for a reset.
    fn flush(&mut self) {
        self.flush_traced(#[cfg(target_arch = "x86_64")] None);
    }
    fn flush_traced(&mut self, #[cfg(target_arch = "x86_64")] trace: Option<&SubmitTrace>) {
        if self.reset_wanted {
            return;
        }
        let Some(dev) = self.dev.as_mut() else { return };
        let mut sent = false;
        while let Some((_, req)) = self.backlog.front() {
            if !dev.has_room(req.segment_count()) {
                break;
            }
            let Some((epoch, req)) = self.backlog.pop_front() else { break };
            let tag = req.tag();
            if let Err(req) = dev.send_traced(req, #[cfg(target_arch = "x86_64")] trace) {
                self.backlog.push_front((epoch, req));
                break;
            }
            let now = now_ns();
            match tag {
                Tag::Sync(serial) => {
                    if let Some(s) = self.syncs.get_mut(&serial) {
                        s.sent_ns = Some(now);
                        if s.warm.is_none() {
                            self.traffic_ns = now;
                        }
                    }
                }
                Tag::Submit { serial, .. } => {
                    if let Some(s) = self.subs.get_mut(&serial) {
                        s.sent_ns.get_or_insert(now);
                    }
                    self.traffic_ns = now;
                }
                Tag::Background => {}
            }
            sent = true;
        }
        if sent {
            KICK.store(true, Ordering::Release);
            // A kgpu that has chosen its deadline but not yet blocked is running, and this
            // wake does not reach it; the count does (`reaper_block`).
            SENT.fetch_add(1, Ordering::AcqRel);
            wake_reaper();
        }
    }

    /// Queue a request nobody waits for.
    fn background(&mut self, req: Request) {
        let _ = self.background_in(self.epoch, req);
    }

    /// Queue a request nobody waits for that names objects of reset epoch `epoch`. A request
    /// for objects from before a reset decision is queued in their epoch, so the confirmed
    /// reset retires it with them instead of sending it to the restarted device, which no
    /// longer has them and would refuse it as a fault; a failed reset keeps it held.
    fn background_in(&mut self, epoch: u64, mut req: Request) -> Option<u64> {
        if !self.can_queue(&req) {
            self.unsendable(req);
            return None;
        }
        if self.reserve_backlog(1)
            .and_then(|()| self.syncs.try_reserve(1).map_err(|_| ENOMEM))
            .and_then(|()| req.prepare()).is_err()
        {
            self.unsendable(req);
            return None;
        }
        let serial = self.serial();
        req.set_tag(Tag::Sync(serial));
        req.admit();
        self.background_receipt(serial);
        self.backlog.push_back((epoch.min(self.epoch), req));
        self.flush();
        Some(serial)
    }

    fn background_receipt(&mut self, serial: u64) {
        self.syncs.insert_reserved(serial, SyncReq {
            ctx: 0, sent_ns: None, upload: None, created: None, holds: Vec::new(), reading: Vec::new(),
            failed: false, why: 0, warm: None,
        });
    }

    /// Consume an already reserved backlog entry and receipt for a resource or context retirement.
    fn queue_retirement(&mut self, epoch: u64, serial: u64, req: Request) -> Option<u64> {
        self.retirement_slots -= 1;
        if !self.can_queue(&req) {
            // A wedged device may still use what the request names, which `unsendable` keeps:
            // so does its receipt, and a wait for it ends on the wedge (EIO), not as freed.
            if self.wedged.is_none() {
                self.syncs.remove(&serial);
            }
            self.unsendable(req);
            return None;
        }
        self.backlog.push_back((epoch, req));
        self.flush();
        Some(serial)
    }

    /// A request that can no longer reach a device: kept for ever while a device that may
    /// still use memory it names was never confirmed reset.
    fn unsendable(&mut self, req: Request) {
        if self.wedged.is_some() {
            if self.backlog.try_reserve(1).is_ok() {
                self.backlog.push_back((self.epoch, req));
            } else {
                core::mem::forget(req); // uncertain DMA remains pinned
            }
        }
    }

    /// Register synchronous request `serial`, take its holds and queue it. A request of the
    /// warm-up step carries the step's fence in `warm`; nobody waits for it.
    fn start_sync(&mut self, serial: u64, req: Request, ctx: u32, holds: &[u32], reading: &[u32], warm: Option<u64>) -> Result<(), i64> {
        self.queue_sync(serial, req, ctx, holds, reading, warm)?;
        self.flush();
        Ok(())
    }

    /// Enroll DMA holds without notifying the device from a waiting caller.
    fn queue_sync(&mut self, serial: u64, mut req: Request, ctx: u32, holds: &[u32], reading: &[u32], warm: Option<u64>) -> Result<(), i64> {
        if !self.can_queue(&req) {
            return Err(EIO);
        }
        // A reset between preparation and queueing invalidates resource identities.
        if holds.iter().any(|id| self.resources.get(id).is_none_or(|r| r.epoch != self.epoch || r.lost)) {
            return Err(EIO);
        }
        let mut held = Vec::new();
        let mut readers = Vec::new();
        held.try_reserve_exact(holds.len()).map_err(|_| ENOMEM)?;
        readers.try_reserve_exact(reading.len()).map_err(|_| ENOMEM)?;
        self.reserve_backlog(1)?;
        self.syncs.try_reserve(1).map_err(|_| ENOMEM)?;
        if warm.is_none() {
            self.done.try_reserve(1).map_err(|_| ENOMEM)?;
        }
        req.prepare()?;
        if warm.is_none() {
            self.done.insert_reserved(serial, None);
        }
        held.extend_from_slice(holds);
        readers.extend_from_slice(reading);
        for id in holds {
            if let Some(r) = self.resources.get_mut(id) {
                r.holds += 1;
            }
        }
        let upload = req.is_upload().then(|| holds.first().copied().zip(req.fence())).flatten();
        self.syncs.insert_reserved(serial, SyncReq {
            upload, created: None, ctx, sent_ns: None, holds: held, reading: readers, failed: false,
            why: 0, warm,
        });
        req.admit();
        self.backlog.push_back((self.epoch, req));
        Ok(())
    }

    /// Drain queued QEMU rendering through a fenced one-pixel transfer of the drawn target.
    /// Publication still waits for the native render fences. kgpu sends the transfer, keeping
    /// device notification out of the waiter's CPU time; its own fence retains the DMA hold.
    fn progress_readback(&mut self) {
        let reaper = REAPER.load(Ordering::Acquire);
        if reaper == 0 || crate::per_cpu::current_thread().is_none_or(|t| t.id == reaper) { return; }
        if self.queue_progress_readback() {
            // Waiters enroll only; kgpu owns device notification.
            SENT.fetch_add(1, Ordering::AcqRel);
            wake_reaper();
        }
    }

    /// Enroll one drain; the caller must hand it to kgpu or send it in this pump.
    fn queue_progress_readback(&mut self) -> bool {
        if !platform_config::is_qemu() || dev::is_svga() || self.reset_wanted || self.resetting || self.stalled
            || !self.backlog.is_empty() { return false; }
        let target = self.subs.values().filter(|s| !s.published && s.requests > 0 && s.sent_ns.is_some())
            .find_map(|s| s.written.iter().chain(s.present.as_ref().map(|p| &p.id)).find_map(|rid| {
                let r = self.resources.get(rid)?;
                let active = r.accepted.iter().filter(|w| !w.ended()).count();
                let writing = r.writers > 0 || s.present.as_ref().is_some_and(|p| p.id == *rid);
                (r.kind == kind::TARGET && writing && active == r.writers as usize
                    && r.accepted.iter().filter(|w| !w.ended()).all(|w| w.ctx == s.ctx)
                    && !r.reading && !r.invalid && !r.lost)
                    .then(|| (s.ctx, *rid, r.backing.clone(), r.pitch))
            }));
        let Some((ctx, rid, backing, pitch)) = target else { return false; };
        let serial = self.serial();
        let fence = self.device_fence();
        let Some(req) = virgl::transfer_from_host(Tag::Sync(serial), ctx, fence, rid, backing, 0, 0, 1, 1, 0, pitch)
            .map(Request::Virgl) else { return false; };
        if !self.dev.as_ref().is_some_and(|d| d.has_room(req.segment_count())) { return false; }
        if let Some(r) = self.resources.get_mut(&rid) { r.reading = true; r.progress_context = Some(ctx); }
        if self.queue_sync(serial, req, ctx, &[rid], &[rid], None).is_ok() {
            self.abandon(serial);
            true
        } else {
            self.end_reading(rid);
            false
        }
    }

    /// The waiter of `serial` left: drop its answer if it came, or when it comes.
    fn abandon(&mut self, serial: u64) {
        self.done.remove(&serial);
    }

    fn take_done(&mut self, serial: &u64) -> Option<Done> {
        self.done.get(serial)?.as_ref()?;
        self.done.remove(serial).flatten()
    }

    /// A request of the warm-up step came back: `ok` is whether the device accepted it, absent
    /// when a confirmed reset ended it. When the step's last request is back, a step the
    /// device accepted warms its pipeline; one it refused counts toward the context's two
    /// refused steps in a row, which quarantine it, and is retried otherwise. A failed
    /// warm-up does not report completion (ruling 33, #1725).
    fn warm_returned(&mut self, ok: Option<bool>) {
        let Some(step) = self.warm_step.as_mut() else { return };
        step.left = step.left.saturating_sub(1);
        match ok {
            Some(false) => step.refused = true,
            None => step.lost = true,
            Some(true) => {}
        }
        if step.left > 0 {
            return;
        }
        let Some(step) = self.warm_step.take() else { return };
        if let Some(ctx) = self.contexts.get_mut(&step.ctx) {
            if step.refused {
                ctx.warm_failures += 1;
                if ctx.state == CtxState::Live && ctx.warm_failures >= 2 {
                    ctx.state = CtxState::Quarantined;
                }
            } else if !step.lost {
                ctx.warm |= 1 << step.pipeline;
                ctx.warm_failures = 0;
                #[cfg(target_arch = "x86_64")]
                if (ctx.warm & ctx.warm_required) == ctx.warm_required { ctx.native_warm_scratch = None; }
            }
        }
        self.settle(step.ctx);
        notify();
    }

    // -----------------------------------------------------------------------------------
    // The device's answers.

    /// `kgpu`'s turn: take the completions the device has returned and the watchdog's
    /// decisions, and send the queued requests that now fit.
    fn pump(&mut self) {
        self.reap_all();
        self.watchdog(now_ns());
        self.flush();
        // The first flush can send a render after its waiter last inspected it.
        // Enroll and send its QEMU drain before this worker blocks; no waiter
        // timeout or unrelated submission is needed to make that fence visible.
        if self.queue_progress_readback() { self.flush(); }
    }

    /// Take completions and watchdog decisions. Native polling also refills
    /// slots just released by those completions, without a worker/timer round
    /// trip between bounded batches on this interrupt-free channel. Other
    /// backends leave publication to kgpu after its startup.
    fn poll_traced(&mut self, #[cfg(target_arch = "x86_64")] trace: Option<&SubmitTrace>) {
        self.reap_all();
        self.watchdog(now_ns());
        if REAPER.load(Ordering::Acquire) == 0 || dev::backend() == abi::backend::GK208 {
            self.flush_traced(#[cfg(target_arch = "x86_64")] trace);
        }
    }

    fn reap_all(&mut self) {
        if self.stalled {
            return;
        }
        let mut any = false;
        loop {
            let reaped = match self.dev.as_mut() {
                Some(dev) => dev.reap(),
                None => break,
            };
            match reaped {
                Reap::Empty => break,
                #[cfg(target_arch = "x86_64")]
                Reap::Accepted(Tag::Submit { serial, .. }) => {
                    any = true;
                    self.last_progress = now_ns();
                    self.present_accepted(serial);
                }
                #[cfg(target_arch = "x86_64")]
                Reap::Accepted(Tag::Sync(_)) => {
                    // Kernel screen presents remain synchronous until the latch.
                    any = true;
                    self.last_progress = now_ns();
                }
                #[cfg(target_arch = "x86_64")]
                Reap::Accepted(_) => { self.fault(); break; }
                Reap::Fault => {
                    self.fault();
                    break;
                }
                #[cfg(target_arch = "x86_64")]
                Reap::Reset(tag) => {
                    any = true;
                    self.last_progress = now_ns();
                    if let Tag::Sync(serial) = tag {
                        if let Some((id, _)) = self.syncs.get(&serial).and_then(|s| s.upload) {
                            if let Some(r) = self.resources.get_mut(&id) {
                                completion::finish_write(&mut r.invalid, &mut r.invalidated_by, serial, false, false);
                            }
                        }
                    }
                    self.ended_tag(tag);
                }
                Reap::Done(d) => {
                    any = true;
                    self.last_progress = now_ns();
                    self.returned(d);
                    if self.stalled {
                        break;
                    }
                }
            }
        }
        // A caller can discover an attributed native fault while kgpu sleeps.
        // Empty means recovery work, not an ordinary receipt; publish an event
        // as well as the wake so a concurrent worker block cannot lose it.
        #[cfg(target_arch = "x86_64")]
        if self.dev.as_ref().is_some_and(|d| matches!(d, Device::Gk208(d) if d.recovery_pending())) {
            notify();
        }
        // The device signals DEVICE_NEEDS_RESET with a configuration change notification
        // (VirtIO 1.3 section 2.1.2), so the status register, an MMIO read, is read only
        // after one. A device that stops answering without it meets the watchdog.
        if !self.reset_wanted
            && CONFIG_CHANGED.swap(false, Ordering::AcqRel)
            && self.dev.as_ref().is_some_and(|d| d.needs_reset())
        {
            self.fault();
        }
        // The interrupt woke the waiters, and the answers' handlers notify them of what they
        // wait for: a fence published, a synchronous answer, a retired submission's holds, a
        // fault. A chunk of a submission still in progress wakes nobody else. `kgpu` sends
        // what the answers made room for.
        if any {
            wake_reaper();
        }
    }

    /// A device fault (section 1.4.1): the device is reset.
    fn fault(&mut self) {
        self.reset_wanted = true;
        notify();
        wake_reaper();
    }

    /// The device returned a request.
    fn returned(&mut self, d: Done) {
        let warm = matches!(d.tag, Tag::Sync(serial) if self.syncs.get(&serial).is_some_and(|s| s.warm.is_some()));
        if !warm {
            self.traffic_ns = now_ns();
        }
        match d.tag {
            Tag::Sync(serial) => self.sync_ended(serial, Some(d)),
            Tag::Submit { serial, last, .. } => self.submit_returned(serial, last, d),
            Tag::Background => {
                if !dev::ok(d.answer) {
                    self.fault();
                }
            }
        }
    }

    /// A request the device will never answer: never sent before a confirmed reset, or
    /// held by the device across one.
    fn ended(&mut self, req: Request) {
        self.ended_tag(req.tag());
        drop(req);
    }
    fn ended_tag(&mut self, tag: Tag) {
        match tag {
            Tag::Sync(serial) => self.sync_ended(serial, None),
            Tag::Submit { serial, .. } => {
                if let Some(s) = self.subs.get_mut(&serial) {
                    s.requests = s.requests.saturating_sub(1);
                }
                // G19's producing MMU error wins over the reset outcome of
                // other chunks in that same submission.
                #[cfg(target_arch = "x86_64")]
                let mmu = self.subs.get(&serial).and_then(|s| s.error)
                    .filter(|answer| dev::backend() == abi::backend::GK208 && answer & !15 == 0x60010000);
                #[cfg(not(target_arch = "x86_64"))]
                let mmu: Option<u32> = None;
                let (status, answer) = mmu.map_or((fence_status::DEVICE_RESET, 0), |answer| (fence_status::DEVICE_ERROR, answer));
                self.publish(serial, status, answer);
                self.retire_if_done(serial);
            }
            Tag::Background => {}
        }
    }

    /// Synchronous request `serial` is over: with the device's answer, or without one
    /// after a confirmed reset.
    fn sync_ended(&mut self, serial: u64, d: Option<Done>) {
        let Some(s) = self.syncs.remove(&serial) else { return };
        if let Some(id) = s.created {
            if d.as_ref().is_some_and(|d| dev::ok(d.answer)) {
                if let Some(r) = self.resources.get_mut(&id).filter(|r| r.epoch == self.epoch) {
                    r.lost = false;
                }
            }
        }
        if s.ctx == 0 && d.as_ref().is_some_and(|d| !dev::ok(d.answer)) {
            self.fault();
        }
        if let Some(fence) = s.warm {
            self.warm_returned(d.as_ref().map(|d| dev::ok(d.answer) && d.matches_fence(fence)));
        }
        if let Some((id, fence)) = s.upload {
            if let Some(d) = &d {
                let device_error = !dev::ok(d.answer);
                let ok = !device_error && d.matches_fence(fence);
                if !ok {
                    if let Some(r) = self.resources.get_mut(&id) {
                        completion::finish_write(&mut r.invalid, &mut r.invalidated_by, serial, false, false);
                    }
                }
                if let Some(ctx) = self.contexts.get_mut(&s.ctx) {
                    if device_error {
                        ctx.totals.device_errors += 1;
                        if let Some(p) = self.procs.get_mut(&ctx.owner) {
                            p.totals.device_errors += 1;
                        }
                        ctx.errors_in_row += 1;
                        if ctx.state == CtxState::Live && ctx.errors_in_row >= 2 {
                            ctx.state = CtxState::Quarantined;
                        }
                    } else if ok {
                        ctx.errors_in_row = 0;
                    }
                }
            }
        }
        for id in &s.holds {
            self.unhold(*id);
        }
        // A normal request can be the last device reader after its CPU
        // owner has returned. Keep a still-active CPU owner's mark intact.
        for &id in &s.reading { self.end_reading(id); }
        if let Some(slot) = self.done.get_mut(&serial) {
            *slot = Some(d.unwrap_or_else(|| Done::none(Tag::Sync(serial))));
        }
        self.settle(s.ctx);
        notify();
    }

    /// One request of submission `serial` came back. Keep the render fence's identity,
    /// but publish only after its requests, including the Parallels completion read, end.
    fn submit_returned(&mut self, serial: u64, last: bool, mut done: Done) {
        let answer = done.answer;
        let Some(sub) = self.subs.get_mut(&serial) else { return };
        sub.requests = sub.requests.saturating_sub(1);
        sub.progress_ns = Some(now_ns());
        if !dev::ok(answer) { sub.error.get_or_insert(answer); }
        if last {
            let submitted = sub.present.is_none();
            // Test point 20 belongs to the actual render completion, not its completion read.
            if submitted && crate::test_control::take(test_point::STALE_FENCE, 0).is_some() {
                done.echoed = done.native_fence.unwrap_or(0).wrapping_add(1);
            }
            sub.native_fence = if dev::backend() == abi::backend::GK208 {
                done.fence.unwrap_or(0)
            } else { done.native_fence.unwrap_or(0) };
            let withheld = if submitted {
                crate::test_control::take_if(test_point::WITHHOLD_FENCE, 0, |p| p != test_point::WITHHOLD_DEPTH)
            } else { None };
            match withheld {
                Some(p) => { if p == test_point::WITHHOLD_ALL { self.stalled = true; } }
                None => sub.result = Some((fence_status::OK, answer)),
            }
        }
        if (last || done.fence.is_some()) && !done.matches_fence(sub.fence) {
            sub.mismatch.get_or_insert(done.echoed as u32);
        }
        let ready = if sub.requests == 0 {
            sub.result.map(|(_, render_answer)| {
                let result = match (sub.error, sub.mismatch) {
                    (Some(error), _) => (fence_status::DEVICE_ERROR, error),
                    (None, Some(echoed)) => (fence_status::FENCE_MISMATCH, echoed),
                    (None, None) => (fence_status::OK, render_answer),
                };
                sub.result = Some(result);
                (sub.ctx, result)
            })
        } else { None };
        if let Some((ctx, result)) = ready {
            // A depth that ended while the completion read was pending no longer holds it.
            let keep = self.contexts.get(&ctx).and_then(|c| c.depth.as_ref())
                .is_some_and(|d| d.kept.contains(&Some(serial)));
            if !keep { self.publish(serial, result.0, result.1); }
        }
        self.retire_if_done(serial);
    }

    /// Give submission `serial`'s result to its callers: its fence, its targets'
    /// publication or invalidation, and its context's error count. Its holds are not
    /// touched: they end after device completion and fence publication.
    fn publish(&mut self, serial: u64, status: u32, answer: u32) {
        let Some(sub) = self.subs.get_mut(&serial) else { return };
        if sub.published {
            // Native PRESENT published its context fence at GET acceptance.
            // Its later latch (or reset retirement) ends the display holds
            // without republishing that context fence (G26 amendment 2).
            let presenting = (sub.requests == 0).then(|| sub.present.take()).flatten();
            if let Some(p) = presenting {
                let ns = self.contexts.get(&sub.ctx).map_or(0, |c| c.ns);
                let fence = (ns as u64) << 32 | sub.n as u64;
                let ctx_id = sub.ctx;
                if let Some(ctx) = self.contexts.get_mut(&ctx_id) {
                    ctx.inflight.retain(|&s| s != serial);
                }
                self.presented(p, status == fence_status::OK, fence, answer);
                self.retire_if_done(serial);
                self.settle(ctx_id);
            }
            return;
        }
        let latched = sub.requests == 0;
        sub.published = true;
        if let Some(writer) = &sub.writer { writer.publish(status); }
        let (ctx_id, n, fence, presenting) = (sub.ctx, sub.n, sub.native_fence, sub.present);
        let deliberate_error = sub.deliberate_error;
        let written = core::mem::take(&mut sub.written);
        let whole = core::mem::take(&mut sub.whole);
        let ok = status == fence_status::OK;
        if let Some(ctx) = self.contexts.get_mut(&ctx_id) {
            #[cfg(target_arch = "x86_64")]
            if ok { ctx.native_probe_mask |= sub.native_probe_mask; }
            if !ok {
                ctx.outcomes.insert_reserved(n, (status, answer));
            }
            ctx.early.insert_reserved(n, ());
            while ctx.early.remove(&(ctx.done_upto + 1)).is_some() {
                ctx.done_upto += 1;
                // In fence order, an OK ends a run of device errors.
                match ctx.outcomes.get(&ctx.done_upto) {
                    None => ctx.errors_in_row = 0,
                    Some(&(fence_status::DEVICE_ERROR, _)) => ctx.errors_in_row += 1,
                    Some(_) => {}
                }
            }
            // An accepted native PRESENT still owns a live display request.
            // Keep its context alive until the adapter retires that latch.
            if presenting.is_none() || latched {
                ctx.inflight.retain(|&s| s != serial);
            }
            if status == fence_status::DEVICE_ERROR {
                ctx.totals.device_errors += 1;
                if let Some(p) = self.procs.get_mut(&ctx.owner) {
                    p.totals.device_errors += 1;
                }
            }
            // Only two consecutive device errors quarantine this context.
            if ctx.state == CtxState::Live && ctx.errors_in_row >= 2 {
                ctx.state = CtxState::Quarantined;
            }
            if presenting.is_some() && ok {
                ctx.flushes.complete(n, answer);
            }
        }
        if let Some(p) = presenting.filter(|_| latched) {
            let ns = self.contexts.get(&ctx_id).map_or(0, |c| c.ns);
            self.presented(p, ok, (ns as u64) << 32 | n as u64, answer);
        }
        for id in &written {
            if let Some(r) = self.resources.get_mut(id) {
                r.writers = r.writers.saturating_sub(1);
                completion::finish_write(&mut r.invalid, &mut r.invalidated_by, serial, ok, whole.contains(id));
                if deliberate_error && r.invalidated_by == serial { r.deliberate_invalidation = serial; }
                if ok {
                    r.generation += 1;
                    r.last = Some(LastWrite { ctx: ctx_id, device_ctx: dev::context_id(ctx_id), fence, serial, answer, kind: dev::draw_kind() });
                }
            }
        }
        for id in written {
            self.free_if_unused(id);
        }
        self.retire_if_done(serial);
        self.settle(ctx_id);
        notify();
    }

    /// End submission `serial`'s holds once the device holds no request of it and its
    /// result has reached callers: a resource it names, its handle destroyed, is freed after
    /// both the device's completion and the submission's fence (section 1.4.1, hold sets),
    /// so a fence kept unpublished keeps its resources too.
    fn retire_if_done(&mut self, serial: u64) {
        let Some(sub) = self.subs.get_mut(&serial) else { return };
        if sub.requests > 0 || !sub.published {
            return;
        }
        let held = core::mem::take(&mut sub.held);
        #[cfg(target_arch = "x86_64")]
        if let Some(mut batch) = sub.sampled.take() {
            batch.next = self.retired_pins.take();
            self.retired_pins = Some(batch);
        }
        if let Some(arena) = self.contexts.get_mut(&sub.ctx).and_then(|ctx| ctx.vertex_arena.as_mut()) {
            arena.ranges.release(serial);
        }
        if let Some(writer) = &sub.writer { writer.end_access(); }
        self.subs.remove(&serial);
        for id in held {
            self.unhold(id);
        }
        notify();
    }

    /// Test point 31's fence-depth mode ends: a fifth SUBMIT waits at the four-in-flight
    /// limit, so the kept answers are published, in fence order.
    fn release_depth(&mut self, id: u32) {
        let Some(mut depth) = self.contexts.get_mut(&id).and_then(|c| c.depth.take()) else { return };
        depth.kept.sort_unstable_by_key(|serial| {
            serial.and_then(|serial| self.subs.get(&serial)).map(|sub| sub.n).unwrap_or(u32::MAX)
        });
        for serial in depth.kept.into_iter().flatten() {
            if let Some((status, answer)) = self.subs.get_mut(&serial).filter(|s| s.requests == 0).and_then(|s| s.result.take()) {
                self.publish(serial, status, answer);
            }
        }
    }

    fn unhold(&mut self, id: u32) {
        if let Some(r) = self.resources.get_mut(&id) {
            r.holds = r.holds.saturating_sub(1);
        }
        self.free_if_unused(id);
    }

    /// Once neither the CPU owner nor a device request reads `id`, end its exclusion,
    /// release a deferred console hold, and retire otherwise unused storage.
    fn end_reading(&mut self, id: u32) {
        if self.resources.get(&id).is_some_and(|r| r.cpu_reading)
            || self.syncs.values().any(|s| s.reading.contains(&id)) {
            return;
        }
        if let Some(r) = self.resources.get_mut(&id) {
            r.reading = false;
            r.progress_context = None;
        }
        self.canvas.retain(|(held, _)| *held != id);
        self.free_if_unused(id);
    }

    /// Free a resource whose handle is gone and that nothing holds.
    fn free_if_unused(&mut self, id: u32) {
        let _ = self.retire_if_unused(id);
    }

    /// Return an unref receipt when removing an unused resource from the core.
    fn retire_if_unused(&mut self, id: u32) -> Option<u64> {
        let r = self.resources.get(&id)?;
        if !r.dropped || r.holds > 0 || r.writers > 0 || r.reading || r.cpu_reading {
            return None;
        }
        let r = self.resources.remove(&id)?;
        gauge(&GPU_RESOURCES, -1);
        if let Some((serial, req)) = r.unref {
            if r.lost {
                self.retirement_slots -= 1;
                self.syncs.remove(&serial);
                return None;
            }
            let req = req.resource(serial, id, r.backing);
            return self.queue_retirement(r.epoch, serial, req);
        }
        // Backing owns its charges, including through other CPU or device holds.
        if r.lost {
            // A confirmed reset ended the device's use of it.
            // Native storage keeps its own mapping/backing registry across
            // reset. Retire that pin too; the storage acknowledgement is
            // unfenced and must not be queued to the replacement epoch.
            #[cfg(target_arch = "x86_64")]
            if dev::backend() == abi::backend::GK208 {
                let _ = dev::resource_unref(Tag::Background, id, Some(r.backing));
            }
            return None;
        }
        // The device may use the backing until it answers the unref, which keeps it.
        let epoch = r.epoch;
        let req = dev::resource_unref(Tag::Background, id, Some(r.backing))?;
        self.background_in(epoch, req)
    }

    /// Destroy the device context of a context that is dropped or quarantined once none of
    /// its submissions awaits its result, and forget a dropped context then.
    fn settle(&mut self, id: u32) {
        let Some(c) = self.contexts.get_mut(&id) else { return };
        if c.busy || !c.inflight.is_empty() || c.state == CtxState::Creating
            || (c.dropped && self.syncs.values().any(|s| s.ctx == id)) {
            return;
        }
        let destroy = c.device_alive && (c.dropped || c.state == CtxState::Quarantined);
        if destroy {
            c.device_alive = false;
        }
        let dropped = c.dropped;
        if destroy {
            if let Some((serial, req)) = c.destroy.take() {
                let _ = self.queue_retirement(self.epoch, serial, req.context(serial, id));
            } else if let Some(req) = dev::ctx_destroy(Tag::Background, id) {
                self.background(req);
            }
        }
        if dropped {
            // Native contexts are logical registry entries. A reset cleared
            // device_alive, so the ordinary destroy above did not retire this ID.
            #[cfg(target_arch = "x86_64")]
            if !destroy && dev::backend() == abi::backend::GK208 {
                let _ = dev::ctx_destroy(Tag::Background, id);
            }
            if let Some(c) = self.contexts.remove(&id) {
                if let Some((serial, _)) = c.destroy {
                    self.retirement_slots -= 1;
                    self.syncs.remove(&serial);
                }
                gauge(&GPU_CONTEXTS, -1);
                if let Some(arena) = c.vertex_arena { self.unhold(arena.id); }
                for scratch in c.private_scratch { self.unhold(scratch.id); }
                for internal in [c.vb, c.scratch, c.scratch_texture] {
                    if let Some(r) = self.resources.get_mut(&internal) {
                        r.dropped = true;
                    }
                    self.free_if_unused(internal);
                }
            }
        }
    }

    // -----------------------------------------------------------------------------------
    // The watchdog and the reset.

    /// The watchdog (section 1.4.1): quarantine the context of a submission or a
    /// synchronous request the device has not answered 2 s after it was sent, and have the
    /// device reset when it then makes no progress for 2 s.
    fn watchdog(&mut self, now: u64) {
        if self.dev.is_none() || self.reset_wanted {
            return;
        }
        if let Some(at) = self.quarantined_at {
            let busy = self.stalled || !self.backlog.is_empty() || self.dev.as_ref().is_some_and(|d| d.outstanding() > 0);
            if !busy {
                self.quarantined_at = None;
            } else if now.saturating_sub(at.max(self.last_progress)) >= limits::WATCHDOG_NS {
                self.reset_wanted = true;
                notify();
                wake_reaper();
                return;
            }
        }
        use core::ops::Bound::{Excluded, Unbounded};
        let mut after = Unbounded;
        while let Some((&serial, sub)) = self.subs.from_bound(after)
            .find(|(_, s)| (!s.published || s.present.is_some())
                && s.sent_ns.is_some_and(|at| now.saturating_sub(at) >= limits::WATCHDOG_NS))
        {
            after = Excluded(serial);
            let (ctx, sent) = (sub.ctx, sub.sent_ns.unwrap_or(now));
            self.note_hung(serial, true, ctx, sent, now);
        }
        let mut after = Unbounded;
        while let Some((&serial, sub)) = self.subs.from_bound(after)
            .find(|(_, s)| (!s.published || s.present.is_some())
                && s.sent_ns.is_some_and(|at| now.saturating_sub(at) >= limits::WATCHDOG_NS))
        {
            after = Excluded(serial);
            self.quarantine(sub.ctx, now);
        }
        let mut after = Unbounded;
        while let Some((&serial, _)) = self.syncs.from_bound(after).find(|(_, s)| {
            !s.failed && s.sent_ns.is_some_and(|at| now.saturating_sub(at) >= limits::WATCHDOG_NS)
        }) {
            after = Excluded(serial);
            if let Some(s) = self.syncs.get(&serial) {
                let (ctx, sent) = (s.ctx, s.sent_ns.unwrap_or(now));
                self.note_hung(serial, false, ctx, sent, now);
            }
            let Some(s) = self.syncs.get_mut(&serial) else { continue };
            s.failed = true;
            s.why = fence_status::DEVICE_HUNG;
            let ctx = s.ctx;
            if ctx != 0 {
                self.quarantine(ctx, now);
            } else {
                self.quarantined_at.get_or_insert(now);
                notify();
            }
        }
    }

    /// Keep the watchdog's account of request `serial` (a submission when `submit`) of
    /// device context `ctx`, sent at `sent`, for `kgpu` to post.
    fn note_hung(&mut self, serial: u64, submit: bool, ctx: u32, sent: u64, now: u64) {
        let Some(dev) = self.dev.as_ref() else { return };
        let q = match dev {
            Device::Virgl(d) => Some(d.view(|t| match *t {
                Tag::Sync(s) => !submit && s == serial,
                Tag::Submit { serial: s, .. } => submit && s == serial,
                Tag::Background => false,
            })),
            // SVGA has command buffers, not a VirtIO descriptor/used ring.
            Device::Svga(_) => None,
            #[cfg(target_arch = "x86_64")]
            Device::Gk208(_) => None,
        };
        let (oldest_serial, oldest_sent) = match q.and_then(|q| q.oldest_tag) {
            Some(Tag::Sync(s)) => (s, self.syncs.get(&s).and_then(|x| x.sent_ns)),
            Some(Tag::Submit { serial: s, .. }) => (s, self.subs.get(&s).and_then(|x| x.sent_ns)),
            _ => (0, None),
        };
        let h = Hung {
            serial,
            submit,
            ctx,
            age_ms: now.saturating_sub(sent) / 1_000_000,
            quiet_ms: now.saturating_sub(self.last_progress) / 1_000_000,
            rung: RUNG.load(Ordering::Acquire),
            backlog: self.backlog.len() as u32,
            warm: self.warm_step.as_ref().map(|w| (w.ctx, w.pipeline)),
            withheld: self.stalled,
            oldest_serial,
            oldest_age_ms: oldest_sent.map_or(0, |at| now.saturating_sub(at) / 1_000_000),
            q,
        };
        match self.hung.iter_mut().find(|x| x.is_none()) {
            Some(slot) => *slot = Some(h),
            None => self.hung_dropped += 1,
        }
    }

    /// Take the watchdog's accounts and the count of those that found no room.
    fn take_hung(&mut self) -> ([Option<Hung>; HUNG_KEPT], u32) {
        (core::mem::replace(&mut self.hung, [None; HUNG_KEPT]), core::mem::take(&mut self.hung_dropped))
    }

    /// Quarantine context `id`: its pending fences fail with `DEVICE_HUNG`, its targets
    /// become invalid, further submissions are refused and its device context is
    /// destroyed. Its work keeps its holds until the device returns it.
    fn quarantine(&mut self, id: u32, now: u64) {
        if let Some(c) = self.contexts.get_mut(&id) {
            if c.state != CtxState::Reset {
                c.state = CtxState::Quarantined;
            }
            c.depth = None;
            let mut pending = [None; limits::IN_FLIGHT];
            for (dst, &serial) in pending.iter_mut().zip(&c.inflight) {
                *dst = Some(serial);
            }
            for serial in pending.into_iter().flatten() {
                self.publish(serial, fence_status::DEVICE_HUNG, 0);
            }
            self.settle(id);
        }
        // No progress is measured from the first quarantine.
        self.quarantined_at.get_or_insert(now);
        notify();
    }

    /// The earliest time the watchdog has something to decide.
    fn next_deadline(&self, now: u64) -> Option<u64> {
        let hangs = self.subs.values().filter(|s| !s.published).filter_map(|s| s.sent_ns);
        let waits = self.syncs.values().filter(|s| !s.failed).filter_map(|s| s.sent_ns);
        let progress = self.quarantined_at.map(|q| q.max(self.last_progress));
        // Probe refilled short work from this submission's own completion progress.
        // A chunk without progress keeps W22's long-wait cadence. The watchdog
        // above still uses the original send time.
        let poll = (matches!(dev::backend(), abi::backend::SVGA3D_DX | abi::backend::GK208)
            && self.dev.as_ref().is_some_and(|d| d.outstanding() > 0) && !self.stalled)
            .then(|| self.subs.values().filter(|s| !s.published)
                .filter_map(|s| s.sent_ns.map(|sent| sent.max(s.progress_ns.unwrap_or(sent))))
                .chain(self.syncs.values().filter(|s| !s.failed).filter_map(|s| s.sent_ns))
                .map(|sent| completion_timing::next_probe(sent, now)).min()
                .unwrap_or_else(|| now.saturating_add(POLL_NS)));
        let presentation = dev::presentation_probe(false).map(|at| if at > now { at } else { now.saturating_add(100_000) });
        // Grace deadlines are independent across processes.
        let grace = self.contexts.values()
            .filter(|x| x.warm_catalogue && x.state == CtxState::Live && !x.dropped && (x.warm & x.warm_required) != x.warm_required)
            .map(|x| x.warm_after).filter(|&g| g > now).min();
        let watchdog = hangs.chain(waits).chain(progress).min().map(|at| (at + limits::WATCHDOG_NS).min(now + EXAMINE_NS));
        watchdog.into_iter().chain(grace).chain(poll).chain(presentation).min()
    }

    /// The reset decision, on `kgpu`: every context fails with `DEVICE_RESET` and every
    /// synchronous wait with EIO, and the device is taken out to be reset outside the lock.
    fn begin_reset(&mut self) -> Option<Device> {
        if !core::mem::replace(&mut self.reset_wanted, false) || self.dev.is_none() {
            return None;
        }
        self.quarantined_at = None;
        self.stalled = false;
        self.resetting = true;
        panic::invalidate();
        self.epoch += 1;
        if dev::is_svga() {
            svga::reset_decided();
        }
        for c in self.contexts.values_mut() {
            c.state = CtxState::Reset;
            c.device_alive = false;
            c.depth = None;
            // Release unused reservations here. Queued destroys retire with
            // the other requests from the old epoch.
            if let Some((serial, _)) = c.destroy.take() {
                self.retirement_slots -= 1;
                self.syncs.remove(&serial);
            }
        }
        while let Some(serial) = self.subs.iter().find(|(_, s)| !s.published).map(|(&k, _)| k) {
            self.publish(serial, fence_status::DEVICE_RESET, 0);
        }
        for s in self.syncs.values_mut() {
            if !s.failed {
                s.failed = true;
                s.why = fence_status::DEVICE_RESET;
            }
        }
        notify();
        self.dev.take()
    }

    /// The device confirmed the reset: nothing it was given, and nothing queued for it
    /// before the decision, is in use any more. Every resource from before is lost.
    fn finish_reset(&mut self, mut dev: Device, up: Result<(), &'static str>) {
        dev.retire_reset_requests(|req| self.ended(req));
        let epoch = self.epoch;
        let queued = self.backlog.len();
        for _ in 0..queued {
            let (at, req) = self.backlog.pop_front().unwrap();
            if at < epoch {
                self.ended(req);
            } else {
                self.backlog.push_back((at, req));
            }
        }
        use core::ops::Bound::{Excluded, Unbounded};
        let mut previous = Unbounded;
        while let Some((&id, _)) = self.resources.from_bound(previous).find(|(_, r)| r.epoch < epoch) {
            previous = Excluded(id);
            if let Some(r) = self.resources.get_mut(&id) {
                r.lost = true;
                if let Some((serial, _)) = r.unref.take() {
                    self.retirement_slots -= 1;
                    self.syncs.remove(&serial);
                }
            }
            self.free_if_unused(id);
        }
        self.display_reset();
        self.resetting = false;
        match up {
            Ok(()) => {
                DOORBELL.store(dev.doorbell(), Ordering::Release);
                self.dev = Some(dev);
            }
            Err(e) => {
                drop(dev);
                self.status = abi::status::DEVICE_FAILED;
                self.reason = e.into();
                while let Some((_, req)) = self.backlog.pop_front() {
                    self.ended(req);
                }
            }
        }
        self.last_progress = now_ns();
        self.flush();
        let mut previous = None;
        loop {
            let next = self.contexts.keys().copied().find(|id| previous.is_none_or(|p| *id > p));
            let Some(id) = next else { break };
            previous = Some(id);
            self.settle(id);
        }
        notify();
    }

    /// The device did not complete the reset: it may still use everything it was given,
    /// so nothing is released, and the core refuses further work.
    fn reset_failed(&mut self, dev: Device) {
        self.wedged = Some(dev);
        self.resetting = false;
        self.status = abi::status::DEVICE_FAILED;
        self.reason = "GPU device reset did not complete".into();
        for s in self.syncs.values_mut() {
            if !s.failed {
                s.failed = true;
                s.why = fence_status::DEVICE_RESET;
            }
        }
        notify();
    }

    // -----------------------------------------------------------------------------------
    // Process reclamation.

    /// Release everything process `tgid` holds: contexts are destroyed once their work
    /// has completed, resources are freed once nothing holds them.
    fn reclaim(&mut self, tgid: u64) {
        display::ended(self, tgid);
        let Some(p) = self.procs.remove(&tgid) else { return };
        for (_, id) in p.contexts {
            if let Some(c) = self.contexts.get_mut(&id) {
                c.dropped = true;
            }
            self.settle(id);
        }
        for (_, id) in p.resources {
            if let Some(r) = self.resources.get_mut(&id) {
                r.dropped = true;
            }
            self.free_if_unused(id);
        }
    }
}

// ---------------------------------------------------------------------------------------
// The watchdog's attribution (#2065).

/// Accounts the core keeps between two `kgpu` passes.
const HUNG_KEPT: usize = 4;
/// Notice lines per account.
const HUNG_LINES: usize = 4;

/// The watchdog's account of a request it failed: which request, its place in the control
/// queue (queue 0), whether a completed doorbell write covered it, and what the device did
/// while it waited.
#[derive(Clone, Copy)]
struct Hung {
    serial: u64,
    submit: bool,
    ctx: u32,
    age_ms: u64,
    /// Since the device last returned a request.
    quiet_ms: u64,
    /// `RUNG` when the watchdog failed it.
    rung: u64,
    backlog: u32,
    /// The catalogue warm-up step on the device: its context and pipeline.
    warm: Option<(u32, u32)>,
    /// Test point 31 is withholding the device's answers.
    withheld: bool,
    /// The serial of the oldest request the device holds, and its age.
    oldest_serial: u64,
    oldest_age_ms: u64,
    q: Option<virgl::QueueView>,
}

/// The nodes the accounts are posted through; a node is reused once its line is written.
// Summaries use a separate node from account lines. If this node is still
// posted, kgpu retains the new counts and retries them after its next wake.
static HUNG_LOSS_NODE: crate::log_notice::Node = crate::log_notice::Node::new();
static RESET_CAUSE_NODE: crate::log_notice::Node = crate::log_notice::Node::new();
static HUNG_NODES: [crate::log_notice::Node; HUNG_KEPT * HUNG_LINES] =
    [const { crate::log_notice::Node::new() }; HUNG_KEPT * HUNG_LINES];

/// One notice line, composed on the stack.
struct NoticeText {
    bytes: [u8; 80],
    len: usize,
}

impl core::fmt::Write for NoticeText {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(self.bytes.len() - self.len);
        self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// Post the watchdog's accounts as log notices, from `kgpu` outside the core's lock: the
/// UART is written later by a thread that logs, or by the idle loop, rather than by this
/// GPU path with its interrupts masked (section 1.16). `accounts` found no room in the core; a line
/// that finds no free node is dropped too, and both are counted.
fn post_hung(hung: &[Option<Hung>; HUNG_KEPT], accounts: u32, pending: &mut (u64, u64)) {
    use core::fmt::Write;
    let mut lines = 0u32;
    let mut post = |f: &dyn Fn(&mut NoticeText) -> core::fmt::Result| {
        let mut t = NoticeText { bytes: [0; 80], len: 0 };
        let _ = f(&mut t);
        let text = core::str::from_utf8(&t.bytes[..t.len]).unwrap_or("[gpu] watchdog");
        if !HUNG_NODES.iter().any(|n| n.post_again(text)) {
            lines += 1;
        }
    };
    for h in hung.iter().flatten() {
        let q = h.q.as_ref();
        let what = if h.submit { "submission" } else { "sync" };
        post(&|t| {
            write!(t, "[gpu] watchdog: {} {} ctx {} failed after {} ms", what, h.serial, h.ctx, h.age_ms)?;
            if let Some(q) = q.filter(|q| q.entry != 0) { write!(t, " cmd {:#x}", q.cmd) } else { Ok(()) }
        });
        let Some(q) = q else {
            post(&|t| write!(t, "[gpu]  device queue quiet {} ms backlog {}", h.quiet_ms, h.backlog));
            continue;
        };
        let notified = match q.entry {
            0 => "returned",
            e if h.rung >= e => "notified",
            _ => "NOT notified",
        };
        post(&|t| {
            write!(t, "[gpu]  queue 0 entry {} head {} {} rung {}", q.entry, q.head, notified, h.rung)?;
            if let Some((c, p)) = h.warm {
                write!(t, " warm {c}.{p}")?;
            }
            if h.withheld { write!(t, " withheld") } else { Ok(()) }
        });
        post(&|t| {
            write!(t, "[gpu]  made {} answered {} used {}/{} quiet {} ms", q.made, q.answered, q.used, q.taken, h.quiet_ms)
        });
        post(&|t| {
            write!(t, "[gpu]  out {} oldest {} cmd {:#x} serial {} age {} ms bl {}",
                q.outstanding, q.oldest, q.oldest_cmd, h.oldest_serial, h.oldest_age_ms, h.backlog)
        });
    }
    pending.0 += u64::from(accounts);
    pending.1 += u64::from(lines);
    if *pending != (0, 0) {
        let mut t = NoticeText { bytes: [0; 80], len: 0 };
        let _ = write!(t, "[gpu] watchdog: {} accounts and {} lines dropped", pending.0, pending.1);
        if HUNG_LOSS_NODE.post_again(core::str::from_utf8(&t.bytes[..t.len]).unwrap_or("")) {
            *pending = (0, 0);
        }
    }
}

// ---------------------------------------------------------------------------------------
// Waiting.

enum Stop {
    Timeout,
    Interrupted,
}

/// Shared completion observation policy.
#[derive(Clone, Copy, PartialEq)]
enum CompletionWait {
    Worker,
    Fence,
    Presentation,
}

/// Sleep between checks. A fence caller makes at most five checks to survive a
/// late worker wake; physical content queries sleep until the accepted latch.
fn wait_for_completion<T>(deadline: Option<u64>, interruptible: bool, mode: CompletionWait,
    mut f: impl FnMut(&mut Core) -> Option<T>) -> Result<T, Stop> {
    let start = now_ns();
    let mut checks = 0;
    loop {
        let seen = EVENTS.load(Ordering::Acquire);
        let found = with_core(|c| {
            if mode == CompletionWait::Fence && checks < 5 {
                c.poll_traced(#[cfg(target_arch = "x86_64")] None);
                checks += 1;
            }
            let found = f(c);
            // VirGL's completion-driven counterpart can need a fenced transfer.
            if found.is_none() { c.progress_readback(); }
            found
        }).flatten();
        if let Some(found) = found { return Ok(found); }
        if deadline.is_some_and(|d| now_ns() >= d) { return Err(Stop::Timeout); }
        if interruptible && crate::syscall::check_signals_for_wait().is_some() { return Err(Stop::Interrupted); }
        wake_reaper();
        let probe = if mode == CompletionWait::Fence {
            completion_timing::caller_probe(start, checks, now_ns())
        } else if mode == CompletionWait::Presentation {
            Some(dev::presentation_probe(true).filter(|&at| at > now_ns())
                .unwrap_or_else(|| now_ns().saturating_add(100_000)))
        } else { None };
        let wake = probe.map(|at| deadline.unwrap_or(u64::MAX).min(at)).or(deadline);
        // The prepared wait holds one braked level through publication and
        // its checks; a kernel thread at baseline 0 takes it (`task::park`).
        let braked = crate::task::park::braked_for_prepared_wait();
        let woke = wait_event_prepared(seen, wake, mode != CompletionWait::Worker && probe.is_some());
        drop(braked);
        if woke.is_err() && interruptible { return Err(Stop::Interrupted); }
    }
}

/// Wait until `f` (run under the core's lock after taking completions) returns a value,
/// the absolute `deadline` passes, or a signal arrives.
fn wait_for<T>(deadline: Option<u64>, interruptible: bool, f: impl FnMut(&mut Core) -> Option<T>) -> Result<T, Stop> {
    wait_for_traced(deadline, interruptible, f, #[cfg(target_arch = "x86_64")] None,
        #[cfg(target_arch = "x86_64")] false, #[cfg(target_arch = "x86_64")] None)
}

fn wait_for_traced<T>(deadline: Option<u64>, interruptible: bool, mut f: impl FnMut(&mut Core) -> Option<T>,
    #[cfg(target_arch = "x86_64")] trace: Option<(&crate::gk208::timing::Readback, u64)>,
    #[cfg(target_arch = "x86_64")] fence_driven: bool,
    #[cfg(target_arch = "x86_64")] submit_trace: Option<&SubmitTrace>,
) -> Result<T, Stop> {
    #[cfg(target_arch = "x86_64")]
    let fence_driven = fence_driven && dev::backend() == abi::backend::GK208;
    #[cfg(target_arch = "x86_64")]
    let _wait = trace.map(|(t, _)| t.phase(false));
    let start = now_ns();
    loop {
        #[cfg(target_arch = "x86_64")]
        if let Some((t, _)) = trace { t.poll(); }
        let seen = EVENTS.load(Ordering::Acquire);
        let (found, polled) = with_core(|c| {
            #[cfg(target_arch = "x86_64")]
            let poll_phase = submit_trace.map(|t| t.scope(SubmitPhase::AdmissionPoll));
            c.poll_traced(#[cfg(target_arch = "x86_64")] submit_trace);
            #[cfg(target_arch = "x86_64")]
            drop(poll_phase);
            #[cfg(target_arch = "x86_64")]
            let inspect_phase = submit_trace.map(|t| t.scope(SubmitPhase::AdmissionInspect));
            let found = f(c);
            #[cfg(target_arch = "x86_64")]
            drop(inspect_phase);
            if found.is_none() { c.progress_readback(); }
            // Native poll has refilled available slots. Hand any remaining
            // queued continuation to kgpu rather than spending the caller's
            // spin window waiting to publish that continuation too.
            let backend = dev::backend();
            let native_queued = backend == abi::backend::GK208
                && REAPER.load(Ordering::Acquire) != 0 && !c.backlog.is_empty();
            #[cfg(target_arch = "x86_64")]
            let native_queued = native_queued && !fence_driven;
            if found.is_none() && native_queued {
                // Also cover a worker that chose its deadline before this
                // handoff but has not yet published its blocked state.
                SENT.fetch_add(1, Ordering::AcqRel);
                wake_reaper();
            }
            let polled = matches!(backend, abi::backend::SVGA3D_DX | abi::backend::GK208)
                && !native_queued && !c.stalled && c.dev.as_ref().is_some_and(|d| d.outstanding() > 0);
            (found, polled)
        })
        .unwrap_or((None, false));
        if let Some(v) = found {
            return Ok(v);
        }
        if deadline.is_some_and(|d| now_ns() >= d) {
            return Err(Stop::Timeout);
        }
        if interruptible && crate::syscall::check_signals_for_wait().is_some() {
            return Err(Stop::Interrupted);
        }
        // Native readback and submit admission own the poll through continuations and the
        // engine receipt. There is no native completion IRQ: handing it to
        // kgpu turns its 250 us poll request into a 5 ms timer dispatch (u8).
        // Between native polls, allow IRQ delivery and release the syscall's
        // preemption level. Signals, deadlines and the watchdog are still checked.
        // A stalled/resetting device still hands recovery back to kgpu.
        let direct_poll = polled && now_ns().saturating_sub(start) < SPIN_POLL_NS;
        #[cfg(target_arch = "x86_64")]
        let direct_poll = direct_poll || (polled && fence_driven);
        if direct_poll {
            #[cfg(target_arch = "x86_64")]
            if let Some((t, _)) = trace { t.spin(); }
            #[cfg(target_arch = "x86_64")]
            let _pause = submit_trace.map(|t| t.scope(SubmitPhase::AdmissionPause));
            #[cfg(target_arch = "x86_64")]
            if fence_driven {
                arch::poll_pause(SPIN_POLL_PAUSE);
                continue;
            }
            for _ in 0..SPIN_POLL_PAUSE {
                core::hint::spin_loop();
            }
            continue;
        }
        let wake = Some(deadline.unwrap_or(u64::MAX).min(now_ns().saturating_add(EXAMINE_NS)));
        // A queued wait holds the one braked level syscall entry takes, and
        // `wait_prepared` releases it only for the halt. A kernel thread (the console's
        // render thread) runs at baseline 0, so it takes a syscall's shape here, one
        // `park::Braked` level (#1826).
        let braked = crate::task::park::braked_for_prepared_wait();
        #[cfg(target_arch = "x86_64")]
        let blocked = trace.map(|_| (now_ns(), crate::time::get_ticks()));
        #[cfg(target_arch = "x86_64")]
        let sleeping = submit_trace.map(|t| t.scope(SubmitPhase::AdmissionSleep));
        let woke = if interruptible { wait_event(seen, wake) } else { wait_event_killable(seen, wake) };
        #[cfg(target_arch = "x86_64")]
        drop(sleeping);
        #[cfg(target_arch = "x86_64")]
        if let (Some((t, stage)), Some((at, tick))) = (trace, blocked) {
            // 1: device outstanding after spin budget; 2: queued/stalled/no
            // outstanding work, for which the caller hands progress to kgpu.
            t.blocked(stage, if polled { 1 } else { 2 }, at, tick);
        }
        drop(braked);
        if woke.is_err() && interruptible {
            return Err(Stop::Interrupted);
        }
    }
}

/// Sleep until a GPU event after `seen`, the absolute `wake`, or a signal, holding a
/// preemption level. The thread joins `WAITERS`, publishes its blocked state, then reads
/// `EVENTS` again, each step in a section of its own, so no step waits for the scheduler's
/// lock while it holds the queue's lock with interrupts masked (section 1.16, #2003).
/// `notify` advances `EVENTS` before it takes waiters off the queue: a thread that joins
/// after the take reads the new count, and one taken before it publishes reads it too,
/// because its wake reached it running.
fn wait_event(seen: u64, wake: Option<u64>) -> Result<(), i32> {
    wait_event_prepared(seen, wake, false)
}
/// As `wait_event`, for a wait that no caught signal ends (`wait_for` with `interruptible`
/// false): the sleep releases the preemption level with the signal pending, for the system
/// call's return to deliver, and only a kill ends the wait (EINTR). Returning at once, as
/// `wait_event` does for a caught signal, sends the caller back into its loop with its
/// preemption level held, so on one CPU `kgpu` does not run.
fn wait_event_killable(seen: u64, wake: Option<u64>) -> Result<(), i32> {
    if !publish_event_wait(seen, wake, false)? {
        return Ok(());
    }
    crate::syscall::blocking_io::wait_prepared_killable(&WAITERS, PrepareOutcome::Queued)
}
fn wait_event_prepared(seen: u64, wake: Option<u64>, fine: bool) -> Result<(), i32> {
    if !publish_event_wait(seen, wake, fine)? {
        return Ok(());
    }
    crate::syscall::blocking_io::wait_prepared(&WAITERS, PrepareOutcome::Queued)
}
/// Join `WAITERS` and publish the blocked state. False when an event after `seen` has already
/// come, which ends the wait.
fn publish_event_wait(seen: u64, wake: Option<u64>, fine: bool) -> Result<bool, i32> {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return Err(crate::syscall::errno::ESRCH);
    };
    if !WAITERS.add_waiter(tid) {
        return Err(crate::syscall::errno::ENOMEM);
    }
    let published = crate::task::scheduler::with_scheduler(|sched| sched.block_current_for_io_with_timeout(wake)).unwrap_or(false);
    if !published {
        WAITERS.finish_wait_for(tid);
        return Err(crate::syscall::errno::ESRCH);
    }
    // A refused fine arm leaves the published coarse scheduler timeout intact.
    if fine { if let Some(at) = wake { crate::time::wakeup::arm(at); } }
    if EVENTS.load(Ordering::Acquire) != seen {
        WAITERS.finish_wait_for(tid);
        return Ok(false);
    }
    Ok(true)
}

/// Send synchronous request `serial` (built with `Tag::Sync(serial)`) in device context
/// `ctx` (0 for no context), holding `holds` until the device returns it, and wait for its
/// answer. The watchdog fails the wait 2 s after the request was sent (EIO), and a signal
/// or a kill ends it (EINTR); either way the request keeps its holds, and the `reading`
/// marks, until the device returns it or a confirmed reset ends it.
fn exec_req(serial: u64, req: Request, ctx: u32, holds: &[u32], reading: &[u32]) -> Result<Done, i64> {
    exec_req_why(serial, req, ctx, holds, reading).map_err(|(e, _)| e)
}

/// [`exec_req`], with an EIO's cause: `fence_status::DEVICE_HUNG` when the watchdog ended
/// the wait, `DEVICE_RESET` when a reset was decided with the request outstanding or the
/// device is out after one, else 0.
fn exec_req_why(serial: u64, req: Request, ctx: u32, holds: &[u32], reading: &[u32]) -> Result<Done, (i64, u32)> {
    send_sync(serial, req, ctx, holds, reading)?;
    await_sync(serial)
}

/// The sending half of [`exec_req_why`]: queue synchronous request `serial` with its holds
/// and `reading` marks. Its answer is taken with [`await_sync`], or left with
/// `Core::abandon` by a caller that stops waiting.
fn send_sync(serial: u64, req: Request, ctx: u32, holds: &[u32], reading: &[u32]) -> Result<(), (i64, u32)> {
    if !ensure_reaper() {
        return Err((ENOMEM, 0));
    }
    with_core(|c| c.start_sync(serial, req, ctx, holds, reading, None))
        .unwrap_or(Err(ENODEV))
        .map_err(|e| (e, if e == EIO { fence_status::DEVICE_RESET } else { 0 }))
}

/// The waiting half of [`exec_req_why`]: the answer to sent request `serial`, or its EIO
/// cause, or EINTR. A request that ends without its answer is abandoned.
fn await_sync(serial: u64) -> Result<Done, (i64, u32)> {
    await_sync_traced(serial, #[cfg(target_arch = "x86_64")] None,
        #[cfg(target_arch = "x86_64")] false)
}

fn await_sync_traced(serial: u64,
    #[cfg(target_arch = "x86_64")] trace: Option<&crate::gk208::timing::Readback>,
    #[cfg(target_arch = "x86_64")] fence_driven: bool,
) -> Result<Done, (i64, u32)> {
    let outcome = wait_for_traced(None, true, |c| {
        if let Some(d) = c.take_done(&serial) {
            return Some(Ok(d));
        }
        c.syncs.get(&serial).filter(|s| s.failed).map(|s| Err(s.why))
    }, #[cfg(target_arch = "x86_64")] trace.map(|t| (t, 2)),
        #[cfg(target_arch = "x86_64")] fence_driven, #[cfg(target_arch = "x86_64")] None);
    match outcome {
        Ok(Ok(d)) => Ok(d),
        other => {
            with_core(|c| c.abandon(serial));
            Err(match other {
                Ok(Err(why)) => (EIO, why),
                _ => (EINTR, 0),
            })
        }
    }
}

/// Build and run one synchronous command, requiring a success answer.
fn exec_ok(build: impl FnOnce(Tag) -> Option<Request>, ctx: u32, holds: &[u32]) -> Result<Done, i64> {
    let serial = with_core(|c| c.serial()).ok_or(ENODEV)?;
    let req = build(Tag::Sync(serial)).ok_or(ENOMEM)?;
    let d = exec_req(serial, req, ctx, holds, &[])?;
    if dev::ok(d.answer) {
        Ok(d)
    } else {
        Err(EIO)
    }
}

// The render thread serializes console observations. Prepare this reusable
// scratch before publishing admission, so background checks do not allocate a
// scanout-sized DMA buffer across the suite's reclamation sample.
#[cfg(target_arch = "x86_64")]
static NATIVE_CONSOLE_BACKING: spin::Mutex<Option<Arc<Pages>>> = spin::Mutex::new(None);
#[cfg(target_arch = "x86_64")]
fn native_console_backing(surface: &crate::gk208::ConsoleSurface) -> Result<Arc<Pages>, &'static str> {
    let bytes = surface.width.checked_mul(surface.height).and_then(|n| n.checked_mul(4))
        .ok_or("native console extent overflow")?;
    let mut storage = NATIVE_CONSOLE_BACKING.lock();
    if let Some(backing) = storage.as_ref() {
        if backing.bytes() != bytes.next_multiple_of(PAGE) {
            return Err("native console readback geometry changed");
        }
        return Ok(backing.clone());
    }
    let backing = Arc::try_new(Pages::new(bytes.div_ceil(PAGE)).ok_or("native console readback allocation")?)
        .map_err(|_| "native console readback allocation")?;
    backing.identify("native-console-readback", 0, 0);
    *storage = Some(backing.clone());
    Ok(backing)
}

/// Observe the latched native console using two CE transfers through the shared
/// queue. Early boot has no admitted device and continues its BAR observation.
#[cfg(target_arch = "x86_64")]
pub(crate) fn native_console_readback(surface: &crate::gk208::ConsoleSurface)
    -> Result<Option<(Arc<Pages>, u64)>, &'static str> {
    if dev::backend() != abi::backend::GK208
        || !with_core(|c| c.status == abi::status::ADMITTED).unwrap_or(false) {
        return Ok(None);
    }
    let bytes = surface.width.checked_mul(surface.height).and_then(|n| n.checked_mul(4))
        .ok_or("native console extent overflow")?;
    let backing = native_console_backing(surface)?;
    let mut first = crate::gpu::byte_buffer::Bytes::new(bytes)
        .map_err(|_| "native console snapshot allocation failed")?;
    let mut last = 0;
    for (index, poison) in [0x55, 0xaa].into_iter().enumerate() {
        let band = [poison; PAGE];
        for at in (0..bytes).step_by(PAGE) { backing.write(at, &band[..PAGE.min(bytes-at)]); }
        backing.maintain(0, bytes, false);
        let (serial, fence) = with_core(|c| (c.serial(), c.device_fence())).ok_or("native console core absent")?;
        let request = crate::gk208::console_readback(Tag::Sync(serial), fence, backing.clone())
            .ok_or("native console CE request refused")?;
        let done = exec_req(serial, Request::Gk208(request), 0, &[], &[])
            .map_err(|_| "native console CE request failed")?;
        if !dev::ok(done.answer) || !done.matches_fence(fence) {
            return Err("native console CE completion mismatch");
        }
        backing.maintain(0, bytes, true);
        if index == 0 { backing.read(0, &mut first); }
        else {
            let mut band = [0; PAGE];
            for at in (0..bytes).step_by(PAGE) {
                let count = PAGE.min(bytes-at);
                backing.read(at, &mut band[..count]);
                if band[..count] != first[at..at+count] { return Err("native console P/~P images differ"); }
            }
        }
        crate::gk208::console_binding(surface)?;
        last = fence;
    }
    Ok(Some((backing, last)))
}

/// Finish a packed span upload on the shared queue before exposing its texture.
#[cfg(target_arch = "x86_64")]
pub(crate) fn native_spans_upload(id: u32, plan: crate::gk208::copy::Plan, backing: Arc<Pages>)
    -> Result<(), &'static str> {
    let (serial, fence) = with_core(|c| (c.serial(), c.device_fence())).ok_or("native spans core absent")?;
    let request = crate::gk208::span_upload(Tag::Sync(serial), fence, id, plan, backing)
        .ok_or("native spans CE upload refused")?;
    let done = exec_req(serial, Request::Gk208(request), 0, &[], &[])
        .map_err(|_| "native spans CE upload failed")?;
    if !dev::ok(done.answer) || !done.matches_fence(fence) {
        return Err("native spans CE upload completion mismatch");
    }
    Ok(())
}

/// Diagnostic transfer through the admitted core queue and its watchdog. The
/// span registry owns the attached backing until its image can be collected.
#[cfg(all(target_arch = "x86_64", feature = "gt710_core_probe"))]
pub(crate) fn native_spans_readback(id: u32, width: u32, height: u32, backing: Arc<Pages>)
    -> Result<[Vec<u8>; 2], &'static str> {
    let bytes = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4))
        .ok_or("native spans readback extent overflow")?;
    if backing.bytes() < bytes { return Err("native spans readback backing too small"); }
    let mut images = [Vec::new(), Vec::new()];
    for image in &mut images {
        image.try_reserve_exact(bytes).map_err(|_| "native spans readback allocation failed")?;
        image.resize(bytes, 0);
    }
    for (index, poison) in [0x55, 0xaa].into_iter().enumerate() {
        let band = [poison; PAGE];
        for at in (0..bytes).step_by(PAGE) { backing.write(at, &band[..PAGE.min(bytes-at)]); }
        backing.maintain(0, bytes, false);
        let (serial, fence) = with_core(|c| (c.serial(), c.device_fence())).ok_or("native spans core absent")?;
        let request = crate::gk208::transfer(Tag::Sync(serial), fence, id, backing.clone(),
            [0,0,width,height], 0, width*4, false).ok_or("native spans CE readback refused")?;
        let done = exec_req(serial, Request::Gk208(request), 0, &[], &[])
            .map_err(|_| "native spans CE readback failed")?;
        if !dev::ok(done.answer) || !done.matches_fence(fence) {
            return Err("native spans CE completion mismatch");
        }
        backing.maintain(0, bytes, true);
        backing.read(0, &mut images[index]);
    }
    Ok(images)
}

/// Attach resources to device contexts, one synchronous `(context, resource)` command a
/// pair, queued together in one batch so the device answers them back to back: a new
/// context takes the process's resources, and a new resource the process's contexts, in
/// one wait instead of a round trip a pair (#2103). Each pair has its own outcome, a
/// success answer or EIO; a signal or a kill ends the wait, and the pairs not yet answered
/// then fail with EINTR. A context that ends also fails its unanswered pairs with EIO,
/// including requests still in the backlog, whose watchdog clock has not started.
fn attach_all(pairs: &[(u32, u32)]) -> Result<Vec<Result<(), i64>>, i64> {
    if pairs.is_empty() {
        return Ok(Vec::new());
    }
    if !ensure_reaper() {
        return Err(ENOMEM);
    }
    let mut serials = Vec::new();
    let mut reqs = Vec::new();
    let mut out = Vec::new();
    let mut results = Vec::new();
    serials.try_reserve_exact(pairs.len()).map_err(|_| ENOMEM)?;
    reqs.try_reserve_exact(pairs.len()).map_err(|_| ENOMEM)?;
    out.try_reserve_exact(pairs.len()).map_err(|_| ENOMEM)?;
    results.try_reserve_exact(pairs.len()).map_err(|_| ENOMEM)?;
    with_core(|c| serials.extend((0..pairs.len()).map(|_| c.serial()))).ok_or(ENODEV)?;
    for (&(ctx, id), &serial) in pairs.iter().zip(&serials) {
        let request = dev::ctx_attach(Tag::Sync(serial), ctx, id);
        if request.is_none() && dev::backend() == abi::backend::VIRGL {
            return Err(ENOMEM);
        }
        reqs.push(request);
    }
    // A pair that could not be queued has its outcome already.
    with_core(|c| {
        for (req, (&(ctx, _), &serial)) in reqs.into_iter().zip(pairs.iter().zip(&serials)) {
            out.push(match req {
                Some(req) => c.start_sync(serial, req, ctx, &[], &[], None).err().map(Err),
                None => Some(Err(EIO)),
            });
        }
    }).ok_or(ENODEV)?;
    let _ = wait_for(None, true, |c| {
        for ((slot, serial), &(ctx, _)) in out.iter_mut().zip(&serials).zip(pairs) {
            if slot.is_some() {
                continue;
            }
            if let Some(d) = c.take_done(serial) {
                *slot = Some(if dev::ok(d.answer) { Ok(()) } else { Err(EIO) });
            } else if c.syncs.get(serial).is_some_and(|s| s.failed)
                || !c.contexts.get(&ctx).is_some_and(|x| matches!(x.state, CtxState::Creating | CtxState::Live) && !x.dropped)
            {
                *slot = Some(Err(EIO));
            }
        }
        out.iter().all(Option::is_some).then_some(())
    });
    if out.iter().any(|o| !matches!(o, Some(Ok(())))) {
        // The waits that failed or were interrupted leave; the device's answers to them are
        // dropped when they come.
        with_core(|c| {
            for &serial in &serials {
                c.abandon(serial);
            }
        });
    }
    results.extend(out.into_iter().map(|o| o.unwrap_or(Err(EINTR))));
    Ok(results)
}

// ---------------------------------------------------------------------------------------
// The interrupt and the reaper thread.

/// The GIC interrupt id of the GPU's INTx line, or of its control queue's MSI-X vector,
/// once the device is up.
pub fn irq() -> Option<u32> {
    match INTID.load(Ordering::Acquire) {
        0 => None,
        id => Some(id),
    }
}

/// The GIC interrupt id of the GPU's configuration-change MSI-X vector, when it uses MSI-X.
pub fn config_irq() -> Option<u32> {
    match CONFIG_INTID.load(Ordering::Acquire) {
        0 => None,
        id => Some(id),
    }
}

/// Defer INTx acknowledgement to the IRQ-enabled worker; MSI-X needs no ISR read
/// (VirtIO 1.3 section 4.1.4.5.2). Wake consumers with bounded, nonblocking queue work.
pub fn handle_interrupt() {
    let start = crate::tracing::providers::gpu::interrupt_begin();
    if ISR.load(Ordering::Acquire) != 0 {
        #[cfg(target_arch = "aarch64")]
        if let Some(id) = irq() {
            arch::mask_irq(id);
        }
        IRQ_PENDING.store(true, Ordering::Release);
    }
    signal(1);
    crate::tracing::providers::gpu::interrupt_end(start);
}

/// The configuration-change MSI-X vector needs no ISR read.
pub fn handle_config_interrupt() {
    let start = crate::tracing::providers::gpu::interrupt_begin();
    signal(2);
    crate::tracing::providers::gpu::interrupt_end(start);
}

/// Wake for a used buffer or configuration change, using the ISR byte's bit meanings.
fn signal(status: u8) {
    if status & 2 != 0 {
        CONFIG_CHANGED.store(true, Ordering::Release);
    }
    EVENTS.fetch_add(1, Ordering::AcqRel);
    WAITERS.try_wake_up_n_from_irq(limits::IN_FLIGHT as u32);
    let tid = REAPER.load(Ordering::Acquire);
    if tid != 0 {
        crate::task::scheduler::wake_thread_any_context(tid);
    }
}

fn acknowledge_interrupt() {
    if !IRQ_PENDING.swap(false, Ordering::AcqRel) {
        return;
    }
    let _access = panic::Access::enter();
    let isr = ISR.load(Ordering::Acquire);
    let status = if isr != 0 { virgl::read_isr(isr) } else { 0 };
    if status & 2 != 0 {
        CONFIG_CHANGED.store(true, Ordering::Release);
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(id) = irq() {
        arch::unmask_irq(id);
    }
}

/// Start `kgpu` if it is not running; false when it cannot be started.
fn ensure_reaper() -> bool {
    loop {
        if REAPER.load(Ordering::Acquire) != 0 {
            return true;
        }
        if REAPER_STARTING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            let started = match crate::task::kthread::kthread_run(reaper, "kgpu") {
                Ok(handle) => {
                    REAPER.store(handle.tid(), Ordering::Release);
                    #[cfg(target_arch = "aarch64")]
                    for id in [irq(), config_irq()].into_iter().flatten() {
                        arch::enable_irq(id);
                    }
                    true
                }
                Err(_) => false,
            };
            REAPER_STARTING.store(false, Ordering::Release);
            return started;
        }
        crate::task::scheduler::yield_current();
    }
}

/// Block `kgpu` until `wake` (or indefinitely) or until a GPU event after `seen` or a send
/// after `sent`. It
/// blocks for I/O: the scheduler applies a wake from interrupt context, such as
/// `handle_interrupt`'s, only to a thread blocked for I/O, so a timer block would leave
/// the device's answers waiting for the next deadline. Once woken it returns without
/// halting for a further interrupt.
fn reaper_block(tid: u64, seen: u64, sent: u64, wake: Option<u64>) {
    // One scheduler section publishes the block and checks for an event since `seen`, so
    // the lock is taken once and waited for with interrupts enabled (section 1.16, #2003).
    crate::task::scheduler::with_scheduler(|sched| {
        sched.block_current_for_io_with_timeout(wake);
        if EVENTS.load(Ordering::Acquire) != seen || SENT.load(Ordering::Acquire) != sent {
            sched.unblock(tid);
        }
    });
    // Interrupt-free devices publish a bounded poll deadline. Arm that deadline
    // on the shared clock-event driver instead of rounding it to a 5ms tick.
    if let Some(at) = wake {
        crate::time::wakeup::arm(at);
    }
    crate::task::scheduler::yield_current();
    crate::arch_halt_while_blocked();
}

/// `kgpu`: takes completions nobody is waiting for, runs the watchdog at its deadlines
/// and at least once per 250 ms while work is outstanding, resets the device when the
/// watchdog or a device fault asks for it, sends the fixed catalogue's warm-up steps, and
/// reclaims what exited processes left, once a second while any process holds GPU state.
fn reaper() {
    // kgpu is a GPU path for its whole life (section 1.16).
    let _path = GpuPath::enter();
    let Some(tid) = crate::task::scheduler::current_thread_id() else { return };
    let mut next_sweep = now_ns();
    let mut hung_losses = (0, 0);
    loop {
        let seen = EVENTS.load(Ordering::Acquire);
        acknowledge_interrupt();
        let now = now_ns();
        // Sends happen under the core's lock, so the deadline accounts for the sends counted here.
        let (deadline, busy, reset, hung, sent) = with_core(|c| {
            c.pump();
            (c.next_deadline(now), !c.procs.is_empty(), c.reset_wanted, c.take_hung(), SENT.load(Ordering::Acquire))
        })
        .unwrap_or((None, false, false, ([None; HUNG_KEPT], 0), SENT.load(Ordering::Acquire)));
        {
            crate::window::scene::invalidate_stale();
            crate::window::ops::publish_ready();
        }
        post_hung(&hung.0, hung.1, &mut hung_losses);
        if reset {
            reset_device(tid);
            continue;
        }
        #[cfg(target_arch = "x86_64")]
        if recover_native_fault() { continue; }
        if busy && now >= next_sweep {
            sweep();
            next_sweep = now + 1_000_000_000;
        }
        let deadline = match (deadline, warm_next()) {
            (Some(d), Some(w)) => Some(d.min(w)),
            (d, w) => d.or(w),
        };
        let wake = match (deadline, busy) {
            (Some(d), true) => Some(d.min(next_sweep)),
            (Some(d), false) => Some(d),
            (None, true) => Some(next_sweep),
            (None, false) => None,
        };
        let wake = if hung_losses != (0, 0) {
            Some(wake.unwrap_or(u64::MAX).min(now + EXAMINE_NS))
        } else {
            wake
        };
        reaper_block(tid, seen, sent, wake);
    }
}

/// Reset the device (VirtIO 1.3 section 2.4) outside the core's lock: write status 0 and
/// wait, within the reset budget, for the device to read it back as 0. Only that
/// confirmation releases what the device was given; without it the device is kept with
/// everything it holds.
fn reset_device(tid: u64) {
    let Some(mut dev) = with_core(|c| c.begin_reset()).flatten() else { return };
    if let Device::Virgl(_) = &dev {
        use core::fmt::Write;
        let [command, detail, serial] = virgl::take_error();
        let mut text = NoticeText { bytes: [0; 80], len: 0 };
        let _ = write!(text, "[gpu] reset cmd={:x} answer={:x} ctx={} field={} serial={}", command >> 32, command as u32, detail >> 32, detail as u32, serial);
        let _ = RESET_CAUSE_NODE.post_again(core::str::from_utf8(&text.bytes[..text.len]).unwrap_or("[gpu] reset"));
    }
    dev.begin_reset();
    let start = now_ns();
    let confirmed = loop {
        if dev.reset_done() {
            break true;
        }
        if now_ns().saturating_sub(start) >= RESET_BUDGET_NS {
            break false;
        }
        reaper_block(tid, EVENTS.load(Ordering::Acquire), SENT.load(Ordering::Acquire), Some(now_ns() + 1_000_000));
    };
    if !confirmed {
        with_core(move |c| c.reset_failed(dev));
        return;
    }
    let up = match &mut dev {
        Device::Virgl(device) => device.restart(),
        Device::Svga(device) => device.restart(),
        #[cfg(target_arch = "x86_64")]
        Device::Gk208(device) => {
            let (held, up) = device.restart();
            if let Err(error) = up.and_then(|()| device.reprobe()) {
                // A fresh native probe may already have published work. A
                // reset of the old epoch cannot release that new backing.
                crate::serial_println!("GT710_NATIVE_REPROBE_REFUSAL {}", error);
                with_core(move |c| {
                    c.reset_failed(dev);
                    for req in held {
                        c.unsendable(Request::Gk208(req));
                    }
                    c.reason = error.into();
                });
                return;
            }
            with_core(move |c| {
                for req in held {
                    c.ended(Request::Gk208(req));
                }
                c.finish_reset(dev, Ok(()));
            });
            return;
        }
    };
    with_core(move |c| c.finish_reset(dev, up));
}

/// An attributed native MMU fault is an adapter recovery, not a core reset.
/// No core epoch advance, resource loss, display reset or peer-context death.
#[cfg(target_arch = "x86_64")]
fn recover_native_fault() -> bool {
    let Some(mut dev) = with_core(|c| {
        if c.dev.as_ref().is_some_and(|d| matches!(d, Device::Gk208(d) if d.recovery_pending())) {
            c.resetting = true;
            c.dev.take()
        } else { None }
    }).flatten() else { return false; };
    let Device::Gk208(native) = &mut dev else { unreachable!() };
    let result = native.recover_fault();
    with_core(move |c| match result {
        Ok(()) => {
            c.dev = Some(dev);
            c.resetting = false;
            c.last_progress = now_ns();
            c.reap_all();
            notify();
        }
        Err(error) => {
            c.reset_failed(dev);
            c.reason = error.into();
        }
    });
    true
}

/// QEMU drains the finite catalogue on its completions. The normal pump runs
/// first and only one warm step can be in flight, so foreground submissions
/// retain queue order without spreading cold programs across interactive frames.
fn warm_deadline(now: u64, traffic: u64, held: u64, started: Option<u64>, eager: bool) -> u64 {
    if eager { return now; }
    let due = traffic.saturating_add(WARM_QUIET_NS).min(held.saturating_add(WARM_GRACE_NS));
    started.filter(|&start| traffic >= start)
        .map_or(due, |start| due.max(start.saturating_add(WARM_GRACE_NS)))
}

/// QEMU gives its finite reserved renderer catalogue priority; other backends keep ID order.
fn warm_context(c: &Core, warming: impl Fn(&Ctx) -> bool) -> Option<u32> {
    if !platform_config::is_qemu() {
        return c.contexts.iter().find(|(_, ctx)| warming(ctx) && !ctx.busy).map(|(&id, _)| id);
    }
    c.contexts.iter().filter(|(_, ctx)| warming(ctx) && !ctx.busy)
        .min_by_key(|(id, ctx)| {
            let reserved = c.procs.get(&ctx.owner).is_some_and(|p|
                p.prepared_context.and_then(|handle| p.contexts.get(&handle)) == Some(*id));
            (!reserved, **id)
        }).map(|(&id, _)| id)
}

/// On `kgpu`: send the next step of the fixed rendering catalogue's warm-up (ruling 33,
/// #1725), one context's first pipeline not yet warmed. One step is on the
/// device at a time, after the context's process-local grace and while the device is
/// neither resetting nor suspected hung, so other requests wait behind at most one step.
/// Outside QEMU, a step waits for `WARM_QUIET_NS` of send/answer quiet, for at most
/// `WARM_GRACE_NS`. If traffic followed the preceding step's start, the next start
/// is at least `WARM_GRACE_NS` after it; while held this returns the next deadline.
/// The step takes the context's submission slot while it is encoded and
/// queued, like a SUBMIT, so its objects and the context's submissions reach the device in
/// the order their objects were allocated. Its requests are synchronous requests of the
/// context under the watchdog that nobody waits on; their answers go to `warm_returned`.
fn warm_next() -> Option<u64> {
    let ready = |c: &Core| {
        c.warm_step.is_none()
            && c.dev.is_some()
            && !c.reset_wanted
            && !c.resetting
            && !c.stalled
            && c.quarantined_at.is_none()
    };
    let warming = |x: &Ctx| x.warm_catalogue && x.owner != 0 && x.state == CtxState::Live && x.device_alive && !x.dropped && (x.warm & x.warm_required) != x.warm_required && now_ns() >= x.warm_after;
    let due = with_core(|c| {
        if !(ready(c) && c.contexts.values().any(warming)) {
            c.warm_held = None;
            return Err(None);
        }
        let now = now_ns();
        let held = *c.warm_held.get_or_insert(now);
        let due = warm_deadline(now, c.traffic_ns, held, c.warm_started_ns, platform_config::is_qemu());
        if now < due {
            return Err(Some(due));
        }
        c.warm_held = None;
        Ok(())
    })
    .unwrap_or(Err(None));
    if let Err(wake) = due {
        return wake;
    }
    // A context whose process has exited is not warmed.
    sweep();
    let picked = with_core(|c| {
        if !ready(c) {
            return None;
        }
        let id = warm_context(c, &warming)?;
        let ctx = c.contexts.get_mut(&id)?;
        let objects = ctx.objects.try_copy()?;
        let dx = ctx.dx.try_copy()?;
        ctx.busy = true;
        let pipeline = (!ctx.warm & ctx.warm_required).trailing_zeros();
        Some((ctx.id, pipeline, objects, dx, [ctx.vb, ctx.scratch, ctx.scratch_texture]))
    })
    .flatten();
    let Some((id, pipeline, mut objects, mut dx_objects, internal)) = picked else { return None };
    let [vb, scratch, scratch_texture] = internal;
    // After an allocation failure no request is sent; the step is tried again later.
    let chunks = if dev::backend() == abi::backend::GK208 {
        #[cfg(target_arch = "x86_64")]
        { native_warm(id, scratch, scratch_texture, pipeline).ok().map(Chunks::Gk208) }
        #[cfg(not(target_arch = "x86_64"))]
        { None }
    } else if dev::is_svga() {
        let target = encode::TargetRes {
            id: scratch,
            format: wire::format::B8G8R8A8_UNORM,
            info: TargetInfo { width: 1, height: 1, invalid: false, format: format::B8G8R8A8 },
        };
        let texel = encode::SourceRes { id: scratch_texture, format: wire::format::B8G8R8A8_UNORM, width: 1, height: 1 };
        svga::encode::warm_pipeline(&mut dx_objects, &target, &texel, pipeline).map(Chunks::Svga)
    } else {
        let mut enc = encode::Enc::new();
        encode::warm_pipeline(&mut enc, &mut objects, vb, scratch, scratch_texture, wire::format::B8G8R8A8_UNORM, FLIP_Y, pipeline);
        // Warm requests are Sync tags, outside progress_readback's Submit
        // search. Complete their scratch draw without depending on other work.
        if platform_config::is_parallels() || platform_config::is_qemu() { enc.completion_read(scratch, 256); }
        enc.finish().filter(|v| !v.is_empty()).map(Chunks::Virgl)
    };
    with_core(|c| {
        let live = c.contexts.get(&id).is_some_and(|x| x.state == CtxState::Live && x.device_alive && !x.dropped);
        if let Some(chunks) = chunks.filter(|_| live && ready(c)) {
            let too_big = matches!(&chunks, Chunks::Virgl(v) if v.iter().any(|w| w.page_count() + 2 > c.queue_size));
            if too_big {
                // A step the queue cannot carry is refused like one the device refuses.
                c.warm_step = Some(WarmStep { ctx: id, pipeline, left: 1, refused: true, lost: false });
                c.warm_returned(Some(false));
            } else {
                let mut reqs = Vec::new();
                let count = match &chunks {
                    Chunks::Virgl(v) => v.len(),
                    Chunks::Svga(v) => v.len(),
                    #[cfg(target_arch = "x86_64")]
                    Chunks::Gk208(v) => v.len(),
                };
                if reqs.try_reserve_exact(count).is_ok() {
                    match chunks {
                        Chunks::Virgl(v) => reqs.extend(v.into_iter().map(|words| {
                            let (serial, fence) = (c.serial(), c.device_fence());
                            (serial, fence, dev::submit_virgl(Tag::Sync(serial), id, Some(fence), words))
                        })),
                        #[cfg(target_arch = "x86_64")]
                        Chunks::Gk208(v) => reqs.extend(v.into_iter().map(|chunk| {
                            let (serial, fence) = (c.serial(), c.device_fence());
                            (serial, fence, Some(dev::submit_gk208(Tag::Sync(serial), fence, chunk)))
                        })),
                        Chunks::Svga(v) => reqs.extend(v.into_iter().map(|chunk| {
                            let (serial, fence) = (c.serial(), c.device_fence());
                            (serial, fence, dev::submit_svga(Tag::Sync(serial), id, Some(fence), chunk))
                        })),
                    }
                    if reqs.iter().all(|(_, _, request)| request.is_some()) {
                        if let Some(ctx) = c.contexts.get_mut(&id) {
                            ctx.objects = objects;
                            ctx.dx = dx_objects;
                        }
                        c.warm_started_ns = Some(now_ns());
                        c.warm_step = Some(WarmStep { ctx: id, pipeline, left: count as u32, refused: false, lost: false });
                        for (serial, fence, req) in reqs {
                            let queued = req.is_some_and(|req| c.start_sync(serial, req, id, &internal, &[], Some(fence)).is_ok());
                            if !queued {
                                c.warm_returned(None);
                            }
                        }
                    }
                }
            }
        }
        if let Some(ctx) = c.contexts.get_mut(&id) {
            ctx.busy = false;
        }
        c.settle(id);
    });
    notify();
    None
}

/// Whether thread group `tgid` has a row, other than `except`, that has not terminated.
fn group_live(m: &crate::process::ProcessManager, tgid: u64, except: Option<crate::process::ProcessId>) -> bool {
    m.iter_processes().any(|(row, p)| {
        Some(row) != except && p.thread_group_id.unwrap_or(row.as_u64()) == tgid && !p.is_terminated()
    })
}

/// Reclaim the GPU state of processes whose threads have exited (PIDs are not reused): a
/// backstop for the exit hooks below.
fn sweep() {
    use core::ops::Bound::Excluded;
    let mut after = 0;
    loop {
        let next = with_core(|c| c.procs.from_bound(Excluded(after)).next()
            .map(|(&tgid, _)| tgid)).flatten();
        let Some(tgid) = next else { break };
        after = tgid;
        let dead = crate::process::with_process_manager(|m| !group_live(m, tgid, None)).unwrap_or(false);
        if dead {
            with_core(|c| c.reclaim(tgid));
        }
    }
}

/// Drop the GPU handles process `tgid` holds, without cancelling its work (section 1.16).
fn reclaim_process(tgid: u64) {
    let _path = GpuPath::enter();
    if with_core(|c| {
        let held = c.procs.contains_key(&tgid);
        c.reclaim(tgid);
        held
    })
    .unwrap_or(false)
    {
        notify();
    }
}

/// Decide reclamation while the process-manager lock still protects the exit commit.
/// The row has already terminated and has not yet been reaped.
pub fn exited_locked(m: &crate::process::ProcessManager, pid: crate::process::ProcessId) -> Option<u64> {
    let p = m.get_process(pid)?;
    let tgid = p.thread_group_id.unwrap_or(pid.as_u64());
    (!group_live(m, tgid, None)).then_some(tgid)
}

/// Redeem an exit or exec's captured GPU owner after releasing the process-manager lock.
pub fn owner_ended(tgid: u64) {
    reclaim_process(tgid);
}

// ---------------------------------------------------------------------------------------
// The system call.

pub(crate) fn caller() -> Result<u64, i64> {
    // The immutable thread account already names the owning group. GPU caller
    // identity must not wait for unrelated exec/startup on PROCESS_MANAGER.
    match crate::syscall::leaf::sys_getpid() {
        crate::syscall::SyscallResult::Ok(group) if group != 0 => Ok(group),
        _ => Err(EINVAL),
    }
}

fn read_arg<T: Plain>(arg: u64, len: u64) -> Result<T, i64> {
    if len != core::mem::size_of::<T>() as u64 {
        return Err(EINVAL);
    }
    crate::syscall::userptr::copy_from_user(arg as *const T).map_err(|_| EFAULT)
}

fn write_arg<T: Plain>(arg: u64, value: &T) -> Result<(), i64> {
    crate::syscall::userptr::copy_to_user(arg as *mut T, value).map_err(|_| EFAULT)
}

fn result(r: Result<u64, i64>) -> SyscallResult {
    match r {
        Ok(v) => SyscallResult::Ok(v),
        Err(e) => SyscallResult::Err(e as u64),
    }
}

/// Test point 2's hold: IRQs masked for `ns` nanoseconds, through the primitive the IRQ
/// gauge times.
fn hold_irqs_masked(ns: u64) {
    crate::arch_without_interrupts(|| {
        let start = now_ns();
        while now_ns().saturating_sub(start) < ns {
            core::hint::spin_loop();
        }
    });
}

/// The native device leaves the core while its restored epoch is measured.
/// Wait through that interval instead of exposing the empty fallback table.
#[cfg(target_arch = "x86_64")]
fn native_reset_barrier(trace: Option<&SubmitTrace>) -> Result<(), i64> {
    if dev::backend() != abi::backend::GK208 { return Ok(()); }
    arch::with_interrupts(|| wait_for_traced(None, true, |c| {
        (!c.reset_wanted && !c.resetting).then_some(())
    }, None, false, trace)).map_err(|_| EINTR)
}

/// `gpu(op, arg, len)`.
pub fn sys_gpu(op: u64, arg: u64, len: u64) -> SyscallResult {
    #[cfg(target_arch = "x86_64")]
    let submit_trace = SubmitTrace::begin(op);
    #[cfg(target_arch="x86_64")]
    if crate::gk208::thermal_halted() {return result(Err(ENODEV));}
    let _path = GpuPath::enter();
    #[cfg(target_arch = "x86_64")]
    let _cost = (dev::backend() == abi::backend::GK208).then(|| crate::gk208::cost::for_op(op));
    #[cfg(target_arch = "x86_64")]
    let _timing = (dev::backend() == abi::backend::GK208 && crate::gk208::timing::enabled())
        .then(|| crate::gk208::timing::Guard::new(caller().unwrap_or(0), op));
    // Test point 3, `emit-diagnostic`: this call writes BreenGL's diagnostic payload, the
    // only kernel output any syscall 416 path makes (section 1.16).
    if crate::test_control::take(test_point::EMIT_DIAGNOSTIC, 0).is_some() {
        crate::serial_println!("BREENGEL-EMIT-DIAGNOSTIC-PAYLOAD");
    }
    let Ok(op) = u32::try_from(op) else { return result(Err(EINVAL)) };
    #[cfg(target_arch = "x86_64")]
    if op != abi::op::VERSION && op <= abi::op::LAST {
        if let Err(error) = native_reset_barrier(submit_trace.as_ref()) { return result(Err(error)); }
    }
    let answer = result(match op {
        abi::op::VERSION => {
            if len != 0 {
                Err(EINVAL)
            } else {
                Ok(abi::INTERFACE_VERSION as u64)
            }
        }
        abi::op::CAPS => op_caps(arg, len),
        o if o > abi::op::LAST => Err(EINVAL),
        o => match with_core(|c| c.admission()) {
            None => Err(ENODEV),
            Some(Err(_)) => Err(ENODEV),
            Some(Ok(())) => match o {
                abi::op::CONTEXT_CREATE => op_context_create(arg, len),
                abi::op::CONTEXT_DESTROY => op_context_destroy(arg, len),
                abi::op::RESOURCE_CREATE => op_resource_create(arg, len),
                abi::op::RESOURCE_DESTROY => op_resource_destroy(arg, len),
                abi::op::UPLOAD => op_upload(arg, len),
                abi::op::SUBMIT => op_submit(arg, len, #[cfg(target_arch = "x86_64")] submit_trace.as_ref()),
                abi::op::WAIT => op_wait(arg, len),
                abi::op::READBACK => op_readback(arg, len),
                abi::op::PRESENT => display::present(arg, len),
                abi::op::COUNTERS => op_counters(arg, len),
                abi::op::SET_MODE => display::set_mode(arg, len),
                abi::op::MODES => display::modes(arg, len),
                abi::op::CURRENT_MODE => display::current_mode(arg, len),
                _ => Err(ENOSYS),
            },
        },
    });
    #[cfg(target_arch = "x86_64")]
    if let Some(trace) = &submit_trace { trace.other(); }
    answer
}

fn op_caps(arg: u64, len: u64) -> Result<u64, i64> {
    if len != core::mem::size_of::<abi::Caps>() as u64 {
        return Err(EINVAL);
    }
    #[cfg(target_arch = "x86_64")]
    if crate::gk208::takeover_started()
        && with_core(|c| NATIVE_STARTING.load(Ordering::Acquire)
            || (c.dev.is_none() && matches!(c.status, abi::status::NO_DEVICE | abi::status::MISSING_CAPABILITY))).unwrap_or(false) {
        arch::with_interrupts(native_caps_startup)?;
    }
    let caps = with_core(|c| c.caps_record()).unwrap_or_else(|| Core::empty().caps_record());
    write_arg(arg, &caps)?;
    Ok(0)
}

/// Claim startup under the core lock, then run hardware work on a kernel worker.
/// A competing first CAPS sleeps through publication, including startup failure.
#[cfg(target_arch = "x86_64")]
fn native_caps_startup() -> Result<(), i64> {
    let start = wait_for(None, true, |c| {
        // An early diagnostic may publish a refusal snapshot without a live
        // device. It is evidence, not a completed startup attempt.
        if NATIVE_STARTING.load(Ordering::Acquire) {
            None
        } else if c.dev.is_some() || !matches!(c.status, abi::status::NO_DEVICE | abi::status::MISSING_CAPABILITY) {
            Some(false)
        } else if !NATIVE_STARTING.swap(true, Ordering::AcqRel) {
            Some(true)
        } else {
            None
        }
    }).map_err(|_| EINTR)?;
    if start {
        // Enabling IRQs does not release syscall entry's preemption hold.
        // Firmware construction and executable probes must let a pinned timer
        // window (and other work) run on the CPU performing initialization.
        if crate::task::kthread::kthread_run(|| {
            // The boot census measures staggered pinned timer windows. Leave
            // that idle measurement ahead of long firmware/channel startup.
            #[cfg(not(feature = "testing"))]
            while !crate::boot::settled::settled() {
                crate::task::scheduler::yield_current();
            }
            // Native startup changes BAR/channel state while the boot console
            // still uses the CPU surface. Finish that pass before takeover.
            let canvas = crate::console::hold_canvas();
            if let Err(error) = crate::gk208::initialize_core() {
                with_core(|c| { c.status = abi::status::DEVICE_FAILED; c.reason = error; });
            }
            drop(canvas);
            NATIVE_STARTING.store(false, Ordering::Release);
            notify();
        }, "kgpustart").is_err() {
            with_core(|c| {
                c.status = abi::status::DEVICE_FAILED;
                c.reason = "native startup worker unavailable".into();
            });
            NATIVE_STARTING.store(false, Ordering::Release);
            notify();
        }
    }
    wait_for(None, true, |_| (!NATIVE_STARTING.load(Ordering::Acquire)).then_some(()))
        .map_err(|_| EINTR)?;
    Ok(())
}

/// Serialize a process's context/resource creation through device attachment and
/// handle publication, so their snapshots cannot both miss each other.
struct CreationGuard {
    owner: u64,
}

impl CreationGuard {
    fn acquire(tgid: u64) -> Result<Self, i64> {
        wait_for(None, true, |c| {
            let p = match c.create_proc(tgid) {
                Ok(p) => p,
                Err(e) => return Some(Err(e)),
            };
            if p.creating {
                return None;
            }
            p.creating = true;
            Some(Ok(()))
        }).map_err(|_| EINTR)??;
        Ok(Self { owner: tgid })
    }
}

impl Drop for CreationGuard {
    fn drop(&mut self) {
        with_core(|c| {
            if let Some(p) = c.procs.get_mut(&self.owner) {
                p.creating = false;
            }
        });
        notify();
    }
}

/// Allocate the DMA storage outside the GPU core lock: the buddy may reclaim.
fn reserve_unref() -> Result<Option<dev::Retirement>, i64> {
    match dev::backend() {
        abi::backend::VIRGL => virgl::reserve_resource_unref().map(dev::Retirement::Virgl).map(Some).ok_or(ENOMEM),
        abi::backend::SVGA3D_DX => svga::Retirement::resource().map(dev::Retirement::Svga).map(Some).ok_or(ENOMEM),
        _ => Ok(None),
    }
}

/// A new resource record: no handle yet, nothing written.
#[allow(clippy::too_many_arguments)]
fn new_res(owner: u64, kind_: u32, format_: u32, width: u32, height: u32, size: u64, pitch: u32, backing: Arc<Pages>, epoch: u64) -> Res {
    Res {
        owner,
        kind: kind_,
        scanout: false,
        format: format_,
        width,
        height,
        size,
        pitch,
        backing,
        unref: None,
        epoch,
        generation: 0,
        last: None,
        accepted: Vec::new(),
        writers: 0,
        invalid: false,
        invalidated_by: 0,
        deliberate_invalidation: 0,
        dropped: false,
        holds: 0,
        window_owner_hold: false,
        lost: false,
        reading: false,
        cpu_reading: false,
        progress_context: None,
        window_sealed: false,
        observed_in: 0,
        composition: None,
        #[cfg(target_arch = "x86_64")]
        native_blend_scratch: Vec::new(),
    }
}

fn op_context_create(arg: u64, len: u64) -> Result<u64, i64> {
    let mut a: abi::ContextCreate = read_arg(arg, len)?;
    let required = abi::context_flags::requirements(a.flags).ok_or(EINVAL)?;
    if a.handle != 0 || a.warmed != 0 || a.reserved != [0; 2] {
        return Err(EINVAL);
    }
    let tgid = caller()?;
    let (handle, warmed) = create_context_for(tgid, required)?;
    a.handle = handle;
    a.warmed = warmed;
    if let Err(e) = write_arg(arg, &a) {
        destroy_context(tgid, handle);
        return Err(e);
    }
    Ok(0)
}

/// Kernel renderers compile only the commands they use. Native client warm-up
/// owns process-charged scratch and cannot run for the kernel's owner 0.
fn create_kernel_context() -> Result<(u64, u32), i64> {
    #[cfg(target_arch = "x86_64")]
    { create_context_with_catalogue(0, false) }
    #[cfg(target_arch = "aarch64")]
    { create_context_for(0, catalogue_mask()) }
}

fn create_context_for(tgid: u64, required: u32) -> Result<(u64, u32), i64> {
    let prepared = with_core(|c| {
        let handle = c.procs.get_mut(&tgid)?.prepared_context.take()?;
        let warmed = c.ctx_of(tgid, handle).and_then(|id| c.contexts.get(&id))
            .filter(|ctx| ctx.state == CtxState::Live && !ctx.dropped && ctx.device_alive
                && ctx.warm_required == required)
            .map(|ctx| ctx.warmed());
        Some((handle, warmed))
    }).flatten();
    if let Some((handle, ready)) = prepared {
        if let Some(warmed) = ready { return Ok((handle, warmed)); }
        destroy_context(tgid, handle);
    }
    create_context_with_requirements(tgid, required)
}

/// Initialize the renderer during window/display setup so catalogue compilation is out
/// of the first frame's path. The prepared context is counted as an ordinary process context;
/// CONTEXT_CREATE transfers its existing handle to the caller, and exit retires it normally.
pub fn prepare_window_renderer(tgid: u64, reserve_next: bool) -> Result<(), i32> {
    prepare_window_renderer_for(tgid, reserve_next, catalogue_mask())
}

/// Reserve and complete only the renderer's declared preparation requirements.
pub fn prepare_window_renderer_for(tgid: u64, reserve_next: bool, required: u32) -> Result<(), i32> {
    // QEMU clients retain ordinary context creation: CREATE must reach
    // registration without waiting for the compositor's whole catalogue.
    if !platform_config::is_parallels() && !(platform_config::is_qemu() && reserve_next) { return Ok(()); }
    let needs_context = with_core(|c| {
        let Some(p) = c.procs.get(&tgid) else { return true; };
        p.contexts.len() < limits::CONTEXTS && p.prepared_context.is_none() && (reserve_next || !p.contexts.values().any(|id|
            c.contexts.get(id).is_some_and(|ctx| ctx.warm_catalogue && ctx.state == CtxState::Live && !ctx.dropped)))
    }).ok_or(ENODEV as i32)?;
    let made = if needs_context {
        let (handle, _) = create_context_with_requirements(tgid, required).map_err(|e| e as i32)?;
        let kept = with_core(|c| {
            let Some(p) = c.procs.get_mut(&tgid) else { return false; };
            if p.prepared_context.is_some() { false } else { p.prepared_context = Some(handle); true }
        }).unwrap_or(false);
        if kept { Some(handle) } else { destroy_context(tgid, handle); None }
    } else { None };
    let ready = wait_for(None, true, |c| {
        let Some(p) = c.procs.get(&tgid) else { return Some(Err(ENODEV)); };
        if let Some(handle) = p.prepared_context {
            let live = p.contexts.get(&handle).and_then(|id| c.contexts.get(id))
                .is_some_and(|ctx| ctx.state == CtxState::Live && !ctx.dropped);
            if !live { return Some(Err(EIO)); }
        }
        let reserved = (platform_config::is_qemu() && reserve_next)
            .then(|| p.prepared_context.and_then(|handle| p.contexts.get(&handle))).flatten();
        for id in p.contexts.values() {
            if reserved.is_some_and(|reserved| reserved != id) { continue; }
            let Some(ctx) = c.contexts.get(id) else { continue; };
            if !ctx.warm_catalogue || ctx.dropped || ctx.state != CtxState::Live { continue; }
            if (ctx.warm & ctx.warm_required) != ctx.warm_required { return None; }
        }
        Some(Ok(()))
    }).map_err(|_| EINTR).and_then(|r| r);
    if ready.is_err() {
        if let Some(handle) = made {
            // Claim the spare under the same lock as CONTEXT_CREATE before retiring it.
            let unused = with_core(|c| {
                let p = c.procs.get_mut(&tgid)?;
                if p.prepared_context == Some(handle) { p.prepared_context.take() } else { None }
            }).flatten();
            if let Some(handle) = unused { destroy_context(tgid, handle); }
        }
    }
    ready.map_err(|e| e as i32)
}

fn create_context_with_catalogue(tgid: u64, warm_catalogue: bool) -> Result<(u64, u32), i64> {
    create_context_with_requirements(tgid, if warm_catalogue { catalogue_mask() } else { 0 })
}

fn create_context_with_requirements(tgid: u64, required: u32) -> Result<(u64, u32), i64> {
    let _creation = CreationGuard::acquire(tgid)?;
    sweep();
    if !ensure_reaper() {
        return Err(ENOMEM);
    }
    // Reserve the context and its internal resources.
    let vb_pages = Arc::try_new(Pages::new(encode::VERTEX_BUFFER_BYTES as usize / PAGE).ok_or(ENOMEM)?)
        .map_err(|_| ENOMEM)?;
    let scratch_pages = Arc::try_new(Pages::new(1).ok_or(ENOMEM)?).map_err(|_| ENOMEM)?;
    let unbacked = Arc::try_new(Pages::none()).map_err(|_| ENOMEM)?;
    let (vb_unref, scratch_unref, texture_unref) = (reserve_unref()?, reserve_unref()?, reserve_unref()?);
    let (id, vb, scratch, scratch_texture) = with_core(|c| {
        let p = c.procs.get_mut(&tgid).ok_or(EIO)?;
        if p.contexts.len() >= limits::CONTEXTS {
            return Err(EAGAIN);
        }
        p.contexts.try_reserve(1).map_err(|_| ENOMEM)?;
        c.contexts.try_reserve(1).map_err(|_| ENOMEM)?;
        let id = c.next_ctx;
        c.next_ctx += 1;
        let ns = c.next_ns;
        c.next_ns += 1;
        let vb = c.next_res;
        let scratch = c.next_res + 1;
        let scratch_texture = c.next_res + 2;
        c.next_res += 3;
        let epoch = c.epoch;
        c.insert_resources([
            (
                vb,
                new_res(
                    0, kind::BUFFER, format::B8G8R8A8, 0, 0, encode::VERTEX_BUFFER_BYTES as u64,
                    256, vb_pages.clone(), epoch,
                ),
                vb_unref,
            ),
            (
                scratch,
                new_res(0, kind::TARGET, format::B8G8R8A8, 1, 1, 0, 256, scratch_pages.clone(), epoch),
                scratch_unref,
            ),
            (
                // Device-only: no transfer names it, so it has no guest backing.
                scratch_texture,
                new_res(0, kind::TEXTURE, format::B8G8R8A8, 1, 1, 0, 256, unbacked, epoch),
                texture_unref,
            ),
        ])?;
        // No device object exists until its creation acknowledgement arrives.
        // A killed creator must not queue UNREF for the unsent suffix.
        for rid in [vb, scratch, scratch_texture] {
            if let Some(r) = c.resources.get_mut(&rid) { r.lost = true; }
        }
        c.insert_ctx(
            id,
            Ctx {
                id,
                owner: tgid,
                ns,
                state: CtxState::Creating,
                dropped: false,
                busy: false,
                device_alive: false,
                destroy: None,
                issued: 0,
                done_upto: 0,
                early: Rows::new(),
                outcomes: Rows::new(),
                inflight: VecDeque::new(),
                totals: Totals::default(),
                objects: encode::Objects::new(),
                dx: svga::encode::Objects::new(0),
                vb,
                vertex_arena: None,
                private_scratch: Vec::new(),
                scratch,
                scratch_texture,
                #[cfg(target_arch = "x86_64")]
                native_warm_scratch: None,
                #[cfg(target_arch = "x86_64")]
                native_probe_mask: 0,
                warm: 0,
                warm_after: 0,
                warm_failures: 0,
                warm_catalogue: required != 0,
                warm_required: required,
                errors_in_row: 0,
                depth: None,
                flushes: present_answers::Answers::new(),
            },
        );
        Ok((id, vb, scratch, scratch_texture))
    })
    .ok_or(ENODEV)??;
    let created = create_device_context(
        tgid,
        id,
        [vb, scratch, scratch_texture],
        &vb_pages,
        &scratch_pages,
    )
    .and_then(|()| {
        with_core(|c| {
            // The watchdog or a reset may have ended the context while it was created.
            if !c
                .contexts
                .get(&id)
                .is_some_and(|x| x.state == CtxState::Creating && x.device_alive)
            {
                return Err(EIO);
            }
            let h = c.handle();
            c.procs.get_mut(&tgid).ok_or(EIO)?.contexts.insert_reserved(h, id);
            let ctx = c.contexts.get_mut(&id).ok_or(EIO)?;
            ctx.state = CtxState::Live;
            ctx.warm_after = now_ns().saturating_add(WARM_GRACE_NS);
            Ok((h, ctx.warmed()))
        })
        .unwrap_or(Err(ENODEV))
    });
    let (handle, warmed) = match created {
        Ok(h) => h,
        Err(e) => {
            with_core(|c| {
                if let Some(ctx) = c.contexts.get_mut(&id) {
                    if ctx.state == CtxState::Creating {
                        ctx.state = CtxState::Live;
                    }
                    ctx.dropped = true;
                }
                c.settle(id);
            });
            return Err(e);
        }
    };
    Ok((handle, warmed))
}

/// Publish internal allocation state from the completion, even if its creator exits.
fn create_internal_resource(ctx: u32, resource: u32, build: impl FnOnce(Tag) -> Option<Request>) -> Result<(), i64> {
    let serial = with_core(|c| c.serial()).ok_or(ENODEV)?;
    let request = build(Tag::Sync(serial)).ok_or(ENOMEM)?;
    if !ensure_reaper() { return Err(ENOMEM); }
    with_core(|c| {
        c.queue_sync(serial, request, ctx, &[], &[], None)?;
        c.syncs.get_mut(&serial).ok_or(EIO)?.created = Some(resource);
        c.flush();
        Ok::<(), i64>(())
    }).ok_or(ENODEV)??;
    let done = await_sync(serial).map_err(|(errno, _)| errno)?;
    if dev::ok(done.answer) { Ok(()) } else { Err(EIO) }
}

/// Create device context `id` with its internal resources and the process's resources
/// attached, then send its fixed state and wait for its fence. The catalogue's programs
/// are warmed afterwards on `kgpu` (`warm_next`), and each `probe_int` routine by its first PROBE. Each
/// wait here is a synchronous device request under the watchdog, ended by a kill (section
/// 1.4.1, program warm-up).
fn create_device_context(tgid: u64, id: u32, internal: [u32; 3], vb_pages: &Arc<Pages>, scratch_pages: &Arc<Pages>) -> Result<(), i64> {
    let [vb, scratch, scratch_texture] = internal;
    if dev::backend() != abi::backend::GK208 {
        create_virtual_context(id)?;
    } else {
        // Counted as alive from the request on, so a failed creation queues
        // the native destroy behind it whatever the device made of it.
        with_core(|c| {
            if let Some(ctx) = c.contexts.get_mut(&id) {
                ctx.device_alive = true;
            }
        });
        exec_ok(|t| dev::ctx_create(t, id), id, &[])?;
    }
    if dev::is_svga() {
        let cid = svga::cid_of(id).ok_or(EIO)?;
        with_core(|c| {
            if let Some(ctx) = c.contexts.get_mut(&id) {
                ctx.dx = svga::encode::Objects::new(cid);
            }
        });
    }
    create_internal_resource(id, vb, |t| dev::resource_create(t, vb, kind::BUFFER, format::R8, encode::VERTEX_BUFFER_BYTES, 1, false))?;
    exec_ok(|t| dev::attach_backing(t, vb, vb_pages.clone()), 0, &[])?;
    exec_ok(|t| dev::ctx_attach(t, id, vb), id, &[])?;
    create_internal_resource(id, scratch, |t| dev::resource_create(t, scratch, kind::TARGET, format::B8G8R8A8, 1, 1, false))?;
    exec_ok(|t| dev::attach_backing(t, scratch, scratch_pages.clone()), 0, &[])?;
    exec_ok(|t| dev::ctx_attach(t, id, scratch), id, &[])?;
    create_internal_resource(id, scratch_texture, |t| dev::resource_create(t, scratch_texture, kind::TEXTURE, format::B8G8R8A8, 1, 1, false))?;
    exec_ok(|t| dev::ctx_attach(t, id, scratch_texture), id, &[])?;
    // The process's live resources, held so none is freed before it is attached.
    let pairs = with_core(|c| {
        let mut pairs = Vec::new();
        if let Some(p) = c.procs.get(&tgid) {
            pairs.try_reserve_exact(p.resources.len()).map_err(|_| ENOMEM)?;
            pairs.extend(p.resources.values().copied()
                .filter(|rid| c.resources.get(rid).is_some_and(|r| !r.lost && !r.dropped))
                .map(|rid| (id, rid)));
        }
        for (_, rid) in &pairs {
            if let Some(r) = c.resources.get_mut(rid) {
                r.holds += 1;
            }
        }
        Ok::<_, i64>(pairs)
    }).ok_or(ENODEV)??;
    let attached = attach_all(&pairs);
    with_core(|c| {
        for &(_, rid) in &pairs {
            c.unhold(rid);
        }
    });
    attached?.into_iter().find(Result::is_err).unwrap_or(Ok(()))?;
    let chunks: Vec<Request> = if dev::backend() == abi::backend::GK208 {
        #[cfg(target_arch = "x86_64")]
        {
            let target = crate::gk208::encode::target(scratch, format::B8G8R8A8).ok_or(EIO)?;
            let source = crate::gk208::encode::target(scratch_texture, format::B8G8R8A8).ok_or(EIO)?;
            let chunks = crate::gk208::encode::warm(target, source, None, None, abi::pipeline::SOLID).ok_or(ENOMEM)?;
            let mut requests = Vec::new();
            requests.try_reserve_exact(chunks.len()).map_err(|_| ENOMEM)?;
            for chunk in chunks {
                let (serial, fence) = with_core(|c| (c.serial(), c.device_fence())).ok_or(ENODEV)?;
                requests.push(dev::submit_gk208(Tag::Sync(serial), fence, chunk));
            }
            requests
        }
        #[cfg(not(target_arch = "x86_64"))]
        { return Err(ENODEV); }
    } else if dev::is_svga() {
        let (serial, fence) = with_core(|c| (c.serial(), c.device_fence())).ok_or(ENODEV)?;
        let chunk = svga::encode::chunk(svga::encode::warm_base()).ok_or(ENOMEM)?;
        let mut requests = Vec::new();
        requests.try_reserve_exact(1).map_err(|_| ENOMEM)?;
        requests.push(dev::submit_svga(Tag::Sync(serial), id, Some(fence), chunk).ok_or(EIO)?);
        requests
    } else {
        let mut objects = with_core(|c| {
            c.contexts.get(&id).ok_or(EIO)?.objects.try_copy().ok_or(ENOMEM)
        }).ok_or(ENODEV)??;
        let mut enc = encode::Enc::new();
        encode::warm_base(&mut enc, &mut objects, vb, scratch, wire::format::B8G8R8A8_UNORM);
        let chunks = enc.finish().filter(|v| !v.is_empty()).ok_or(ENOMEM)?;
        let mut reqs = Vec::new();
        reqs.try_reserve_exact(chunks.len()).map_err(|_| ENOMEM)?;
        for words in chunks {
            let (serial, fence) = with_core(|c| (c.serial(), c.device_fence())).ok_or(ENODEV)?;
            reqs.push(dev::submit_virgl(Tag::Sync(serial), id, Some(fence), words).ok_or(ENOMEM)?);
        }
        with_core(|c| if let Some(ctx) = c.contexts.get_mut(&id) { ctx.objects = objects; });
        reqs
    };
    for req in chunks {
        let Tag::Sync(serial) = req.tag() else { return Err(EIO) };
        let fence = req.fence();
        let live = with_core(|c| {
            c.contexts
                .get(&id)
                .is_some_and(|ctx| ctx.state == CtxState::Creating && ctx.device_alive)
        })
        .ok_or(ENODEV)?;
        if !live {
            return Err(EIO);
        }
        let d = exec_req(serial, req, id, &[vb, scratch, scratch_texture], &[])?;
        if !dev::ok(d.answer) || !fence.is_some_and(|f| d.matches_fence(f)) {
            return Err(EIO);
        }
    }
    #[cfg(target_arch = "x86_64")]
    if dev::backend() == abi::backend::GK208 {
        let required = with_core(|c| c.contexts.get(&id).map(|ctx| ctx.warm_required))
            .flatten().ok_or(ENODEV)?;
        // A tiny CE upload is fixed input setup, not catalogue warm-up. Do it on
        // the creating caller's killable wait, avoiding a kgpu self-wait.
        let inputs = if required & !(1 << abi::pipeline::SOLID) != 0 {
            Some(native_warm_scratch(tgid)?)
        } else { None };
        with_core(|c| {
            let ctx = c.contexts.get_mut(&id).ok_or(EIO)?;
            if ctx.state != CtxState::Creating || !ctx.device_alive { return Err(EIO); }
            ctx.native_warm_scratch = inputs;
            // The base SOLID draw has already returned its native release.
            ctx.warm |= 1 << abi::pipeline::SOLID;
            Ok(())
        }).ok_or(ENODEV)??;
    }
    Ok(())
}

fn create_virtual_context(id: u32) -> Result<(), i64> {
    // Allocate the DMA buffers outside the core lock, before publishing either command.
    let (serial, receipt) = with_core(|c| (c.serial(), c.serial())).ok_or(ENODEV)?;
    let (destroy, create) = if dev::is_svga() {
        let destroy = dev::Retirement::Svga(svga::Retirement::context().ok_or(ENOMEM)?);
        (destroy, dev::ctx_create(Tag::Sync(serial), id).ok_or(ENOMEM)?)
    } else {
        let destroy = dev::Retirement::Virgl(virgl::reserve_ctx_destroy(Tag::Sync(receipt), id).ok_or(ENOMEM)?);
        let create = Request::Virgl(virgl::ctx_create(Tag::Sync(serial), id).ok_or(ENOMEM)?);
        (destroy, create)
    };
    with_core(|c| {
        if !c.contexts.get(&id).is_some_and(|ctx| ctx.state == CtxState::Creating) {
            return Err(EIO);
        }
        // Queue CREATE while leaving room for the future DESTROY. Both the
        // reservation and the live bit are installed before the first flush.
        c.reserve_backlog(2)?;
        c.syncs.try_reserve(2).map_err(|_| ENOMEM)?;
        c.queue_sync(serial, create, id, &[], &[], None)?;
        c.background_receipt(receipt);
        c.retirement_slots += 1;
        let ctx = c.contexts.get_mut(&id).unwrap();
        ctx.destroy = Some((receipt, destroy));
        ctx.device_alive = true;
        c.flush();
        Ok(())
    }).ok_or(ENODEV)??;
    let done = await_sync(serial).map_err(|(errno, _)| errno)?;
    if dev::ok(done.answer) { Ok(()) } else { Err(EIO) }
}

fn op_context_destroy(arg: u64, len: u64) -> Result<u64, i64> {
    let a: abi::Handle = read_arg(arg, len)?;
    if a.reserved != 0 {
        return Err(EINVAL);
    }
    let tgid = caller()?;
    if destroy_context(tgid, a.handle) {
        // Explicit renderer teardown also gives back its unused preparation. Keep a spare
        // across window churn; a window can disappear before its process starts rendering.
        let unused = with_core(|c| {
            let p = c.procs.get_mut(&tgid)?;
            let prepared = p.prepared_context?;
            let has_renderer = p.contexts.iter().any(|(&handle, id)| handle != prepared
                && c.contexts.get(id).is_some_and(|ctx| ctx.warm_catalogue && !ctx.dropped));
            if has_renderer { None } else { p.prepared_context.take() }
        }).flatten();
        if let Some(handle) = unused { destroy_context(tgid, handle); }
        Ok(0)
    } else {
        Err(EINVAL)
    }
}

/// Drop a context handle; the device context goes once its submitted work completes.
fn destroy_context(tgid: u64, handle: u64) -> bool {
    with_core(|c| {
        let Some(p) = c.procs.get_mut(&tgid) else { return false; };
        if p.prepared_context == Some(handle) { p.prepared_context = None; }
        let Some(id) = p.contexts.remove(&handle) else { return false; };
        if let Some(ctx) = c.contexts.get_mut(&id) {
            ctx.dropped = true;
        }
        c.settle(id);
        true
    })
    .unwrap_or(false)
}

/// A new native image must have texels initialized to 0 before its handle
/// becomes visible. A storage acknowledgement alone leaves recycled VRAM intact.
/// This CE initialization does not count as a caller's render or publish a frame.
#[cfg(target_arch = "x86_64")]
fn initialize_native_image(id: u32, backing: Arc<Pages>, width: u32, height: u32, pitch: u32) -> Result<(), i64> {
    backing.maintain(0, backing.bytes(), false);
    let (serial, fence) = with_core(|c| (c.serial(), c.device_fence())).ok_or(ENODEV)?;
    let request = dev::initialize_image(Tag::Sync(serial), 0, fence, id, backing,
        0, 0, width, height, 0, pitch).ok_or(ENOMEM)?;
    let done = exec_req(serial, request, 0, &[id], &[])?;
    if !dev::ok(done.answer) || !done.matches_fence(fence) { return Err(EIO); }
    Ok(())
}

fn op_resource_create(arg: u64, len: u64) -> Result<u64, i64> {
    let mut a: abi::ResourceCreate = read_arg(arg, len)?;
    if a.handle != 0 || a.reserved != [0; 3] || a.flags & !abi::resource_flag::SCANOUT != 0
        || (a.flags != 0 && a.kind != kind::TARGET)
    {
        return Err(EINVAL);
    }
    let tgid = caller()?;
    let _creation = CreationGuard::acquire(tgid)?;
    let max = with_core(|c| c.caps.max_width).unwrap_or(0);
    let (bytes, pitch) = match a.kind {
        kind::TARGET | kind::TEXTURE => {
            match (a.kind, a.format) {
                (_, format::B8G8R8A8) | (_, format::R8G8B8A8) | (kind::TEXTURE, format::R8) => {}
                _ => return Err(EINVAL),
            }
            if a.width == 0 || a.height == 0 || a.width > max || a.height > max || a.size != 0 {
                return Err(EINVAL);
            }
            // Guest staging stays linear. Native images use a GOB-wide row;
            // block padding belongs to VRAM, not the guest-backing quota.
            let packed = a.width * format::bytes(a.format);
            let pitch = match dev::backend() {
                abi::backend::SVGA3D_DX => packed,
                abi::backend::GK208 => packed.next_multiple_of(64),
                _ => packed.next_multiple_of(256),
            };
            (pitch as u64 * a.height as u64, pitch)
        }
        kind::BUFFER => {
            if a.format != 0 || a.width != 0 || a.height != 0 || a.size == 0 || a.size > BUFFER_MAX {
                return Err(EINVAL);
            }
            (a.size, 0)
        }
        _ => return Err(EINVAL),
    };
    let frames = (bytes as usize).div_ceil(PAGE);
    let charge = (frames * PAGE) as u64;
    sweep();
    // Reserve against mappings under the mapping lock mmap and brk take
    // (E2.8). The Pages object carries the reservation until its last DMA
    // hold ends.
    let space = crate::memory::address_space::space_of(tgid).ok_or(EINVAL)?;
    let charged_limits = crate::memory::address_space::reserve_gpu_bytes(&space, charge).ok_or(ENOMEM)?;
    let Some(mut pages) = Pages::new(frames) else {
        charged_limits.release_gpu_bytes(charge);
        return Err(ENOMEM);
    };
    pages.charge_to(charged_limits);
    let (id, quota_charge) = with_core(|c| {
        let p = c.procs.get_mut(&tgid).ok_or(EIO)?;
        if p.resources.len() >= RESOURCE_QUOTA {
            return Err(EAGAIN);
        }
        p.resources.try_reserve(1).map_err(|_| ENOMEM)?;
        let q = QuotaCharge::try_new(&p.quota, charge, false).ok_or(ENOMEM)?;
        let id = c.next_res;
        c.next_res += 1;
        Ok((id, q))
    }).ok_or(ENODEV)??;
    pages.charge_quota(quota_charge);
    let pages = Arc::try_new(pages).map_err(|_| ENOMEM)?;
    let unref = reserve_unref()?;
    let width = if a.kind == kind::BUFFER { a.size as u32 } else { a.width };
    let height = if a.kind == kind::BUFFER { 1 } else { a.height };
    // The record exists, held by its creation and without a handle, from before the
    // device is asked to create it, so whatever happens the device's resource is unref'd.
    with_core(|c| {
        let mut r = new_res(tgid, a.kind, a.format, a.width, a.height, a.size, pitch, pages.clone(), c.epoch);
        r.scanout = a.flags & abi::resource_flag::SCANOUT != 0;
        r.holds = 1;
        c.insert_res(id, r, unref)
    }).ok_or(ENODEV)??;
    let scanout = a.flags & abi::resource_flag::SCANOUT != 0;
    let mut outcome = exec_ok(|t| dev::resource_create(t, id, a.kind, a.format, width, height, scanout), 0, &[])
        .map(drop);
    if outcome.is_ok() {
        outcome = exec_ok(|t| dev::attach_backing(t, id, pages.clone()), 0, &[]).map(drop);
    }
    #[cfg(target_arch = "x86_64")]
    if outcome.is_ok() && dev::backend() == abi::backend::GK208 && a.kind != kind::BUFFER {
        outcome = initialize_native_image(id, pages.clone(), width, height, pitch);
    }
    if outcome.is_ok() {
        outcome = (|| {
            let pairs = with_core(|c| {
                let mut pairs = Vec::new();
                if let Some(p) = c.procs.get(&tgid) {
                    pairs.try_reserve_exact(p.contexts.len()).map_err(|_| ENOMEM)?;
                    pairs.extend(p.contexts.values().map(|&ctx| (ctx, id)));
                }
                Ok::<_, i64>(pairs)
            }).ok_or(ENODEV)??;
            let attached = attach_all(&pairs)?;
            for ((ctx, _), attached) in pairs.into_iter().zip(attached) {
                if let Err(e) = attached {
                    // A context that ended meanwhile needs no attachment.
                    let ended = with_core(|c| !c.contexts.get(&ctx).is_some_and(|x| x.state == CtxState::Live && x.device_alive && !x.dropped))
                        .unwrap_or(true);
                    if !ended {
                        return Err(e);
                    }
                }
            }
            Ok(())
        })();
    }
    let handle = with_core(|c| {
        let publish = outcome.is_ok() && c.procs.contains_key(&tgid);
        if let Some(r) = c.resources.get_mut(&id) {
            r.holds -= 1;
            r.dropped = !publish;
        }
        if publish {
            let h = c.handle();
            c.procs.get_mut(&tgid)?.resources.insert_reserved(h, id);
            Some(h)
        } else {
            c.free_if_unused(id);
            None
        }
    })
    .flatten();
    outcome?;
    a.handle = handle.ok_or(ENODEV)?;
    if let Err(e) = write_arg(arg, &a) {
        let _ = destroy_resource(tgid, a.handle);
        return Err(e);
    }
    Ok(0)
}

fn op_resource_destroy(arg: u64, len: u64) -> Result<u64, i64> {
    let a: abi::Handle = read_arg(arg, len)?;
    if a.reserved != 0 {
        return Err(EINVAL);
    }
    let tgid = caller()?;
    let retiring = destroy_resource(tgid, a.handle).ok_or(EINVAL)?;
    // With no work holding the resource, completion of DESTROY includes its unref:
    // the next allocation can reuse the released quota without undercounting DMA backing.
    // A handle destroyed while work holds it still returns immediately.
    if let Some(serial) = retiring {
        match wait_for(None, true, |c| match c.syncs.get(&serial) {
            None => Some(Ok(())),
            Some(s) if s.failed => Some(Err(EIO)),
            Some(_) => None,
        }) {
            Ok(result) => result?,
            Err(_) => return Err(EINTR),
        }
    }
    Ok(0)
}

/// Remove a resource handle and retire storage after its hold set drains (section 1.4.1).
/// An unused resource returns the unref receipt; a held resource has no receipt yet.
fn destroy_resource(tgid: u64, handle: u64) -> Option<Option<u64>> {
    with_core(|c| {
        let id = c.procs.get_mut(&tgid)?.resources.remove(&handle)?;
        if let Some(r) = c.resources.get_mut(&id) {
            r.dropped = true;
        }
        Some(c.retire_if_unused(id))
    })
    .flatten()
}

/// One of the process's resources as `SUBMIT` sees it.
struct Entry {
    handle: u64,
    id: u32,
    kind: u32,
    format: u32,
    width: u32,
    height: u32,
    size: u64,
    invalid: bool,
    /// A buffer's backing, read once into the submission's snapshot.
    backing: Option<Arc<Pages>>,
    /// A window composition source alias (414 op 19): the resolvers accept it as a source
    /// and refuse it as a target, a copy destination or a buffer.
    sample_only: bool,
}

/// The process's resources as the validator and translator see them.
struct View {
    entries: Vec<Entry>,
}

impl View {
    fn of(c: &Core, tgid: u64) -> Result<View, i64> {
        let mut entries = Vec::new();
        if let Some(p) = c.procs.get(&tgid) {
            entries.try_reserve_exact(p.resources.len()).map_err(|_| ENOMEM)?;
            for (&handle, &id) in p.resources.iter() {
                if let Some(r) = c.resources.get(&id) {
                    if !r.lost {
                        entries.push(Entry {
                            handle,
                            id,
                            kind: r.kind,
                            format: r.format,
                            width: r.width,
                            height: r.height,
                            size: r.size,
                            invalid: r.invalid,
                            backing: (r.kind == kind::BUFFER).then(|| r.backing.clone()),
                            sample_only: false,
                        });
                    }
                }
            }
        }
        Ok(View { entries })
    }

    /// Add a composition's source aliases, each a sample-only entry for the target it names.
    /// Handles come from the core's one handle sequence, so no alias equals a handle the
    /// process has; the entries stay in handle order.
    fn add_aliases(&mut self, aliases: &[Alias]) -> Result<(), i64> {
        if aliases.is_empty() {
            return Ok(());
        }
        self.entries.try_reserve(aliases.len()).map_err(|_| ENOMEM)?;
        let mut found = Vec::new();
        found.try_reserve_exact(aliases.len()).map_err(|_| ENOMEM)?;
        with_core(|c| {
            found.extend(aliases.iter().filter_map(|x| {
                let r = c.resources.get(&x.id).filter(|r| !r.lost && r.kind == kind::TARGET)?;
                Some(Entry { handle: x.handle, id: x.id, kind: r.kind, format: r.format, width: r.width,
                    height: r.height, size: r.size, invalid: r.invalid, backing: None, sample_only: true })
            }));
        }).ok_or(ENODEV)?;
        if found.len() != aliases.len() || found.iter().any(|e| self.get(e.handle).is_some()) {
            return Err(EINVAL);
        }
        self.entries.extend(found);
        self.entries.sort_unstable_by_key(|e| e.handle);
        Ok(())
    }

    /// The entries are in handle order (the process's map is), so a lookup is a binary search.
    fn get(&self, handle: u64) -> Option<&Entry> {
        self.entries.binary_search_by_key(&handle, |e| e.handle).ok().map(|i| &self.entries[i])
    }

    fn has_id(&self, id: u32) -> bool {
        self.entries.iter().any(|e| e.id == id)
    }
}

/// One buffer range a stream names, copied into the snapshot at word `first`.
struct Range {
    handle: u64,
    offset: u64,
    bytes: u64,
    first: usize,
}

/// The buffer ranges a stream names, copied once at `SUBMIT` before validation:
/// validation, the work estimate and translation all read this copy, never the buffer
/// (`docs/gui/gpu.md` section 1.4.1, buffers are snapshotted at submission).
struct Snapshot {
    ranges: Vec<Range>,
    words: WordBuf,
    /// The copy's charge to the process (section 1.16).
    _charge: Option<Charge>,
    /// The range the last lookup found: commands read their ranges in stream order.
    hint: Cell<usize>,
}

impl Snapshot {
    /// Copy every `DRAW_BUFFER` range of `stream` that lies inside a buffer the process
    /// owns. The copy stops at the first malformed command, where validation refuses the
    /// stream, and takes at most the instance limit's rectangles, which bounds every range
    /// validation reads.
    fn take(stream: &WordBuf, view: &View, tgid: u64) -> Result<Snapshot, i64> {
        let mut snap = Snapshot { ranges: Vec::new(), words: WordBuf::new(), _charge: None, hint: Cell::new(0) };
        let total = stream.len();
        let mut rects = 0u64;
        let mut at = 0usize;
        while total - at >= 2 {
            let code = stream.word(at);
            let len = stream.word(at + 1) as usize;
            if len < 2 || len > total - at {
                break;
            }
            if (code == stream::cmd::DRAW_BUFFER && len == 8)
                || (code == abi::draw::COMMAND && len >= abi::draw::HEADER && stream.word(at+2) == abi::pipeline::COVERAGE_SPANS) {
                let parameters = code == abi::draw::COMMAND;
                let hi = if parameters {6} else {4};
                let handle = stream.word(at + hi) as u64 | (stream.word(at + hi+1) as u64) << 32;
                let offset = if parameters {0} else {stream.word(at + 6) as u64};
                let count = if parameters {0} else {stream.word(at + 7) as u64};
                let bytes = if parameters {stream.word(at+8) as u64} else {16 * count};
                let fits = |e: &&Entry| offset % 16 == 0 && offset + bytes <= e.size && bytes <= limits::BUFFER_BYTES && bytes % 4 == 0 && rects + count <= limits::INSTANCES;
                if view.get(handle).filter(fits).and_then(|e| e.backing.as_ref()).is_some() {
                    snap.ranges.try_reserve(1).map_err(|_| ENOMEM)?;
                    snap.ranges.push(Range { handle, offset, bytes, first: 0 });
                    rects += count;
                }
            }
            at += len;
        }
        // Merge overlapping requests before copying, including repeated parameter buffers.
        snap.ranges.sort_unstable_by_key(|r| (r.handle, r.offset));
        let mut used = 0usize;
        for i in 0..snap.ranges.len() {
            if used > 0 && snap.ranges[used-1].handle == snap.ranges[i].handle
                && snap.ranges[i].offset <= snap.ranges[used-1].offset + snap.ranges[used-1].bytes {
                let end = (snap.ranges[i].offset + snap.ranges[i].bytes)
                    .max(snap.ranges[used-1].offset + snap.ranges[used-1].bytes);
                snap.ranges[used-1].bytes = end - snap.ranges[used-1].offset;
            } else {
                snap.ranges.swap(used, i);
                used += 1;
            }
        }
        snap.ranges.truncate(used);
        let total: u64 = snap.ranges.iter().map(|r| r.bytes).sum();
        if total > 0 {
            snap._charge = Some(Charge::new(tgid, total.div_ceil(PAGE as u64) * PAGE as u64, true)?);
        }
        let mut copied = 0u64;
        for r in &mut snap.ranges {
            copied = copied.checked_add(r.bytes).ok_or(EINVAL)?;
            if copied > limits::BUFFER_BYTES { return Err(EINVAL); }
            r.first = snap.words.len();
            let backing = view.get(r.handle).and_then(|e| e.backing.as_ref()).ok_or(EINVAL)?;
            let mut chunk = [0u8; 256];
            let mut done = 0u64;
            while done < r.bytes {
                let n = (r.bytes-done).min(chunk.len() as u64) as usize;
                backing.read((r.offset+done) as usize, &mut chunk[..n]);
                for w in chunk[..n].chunks_exact(4) {
                    if !snap.words.push(u32::from_le_bytes(w.try_into().unwrap())) { return Err(ENOMEM); }
                }
                done += n as u64;
            }
        }
        Ok(snap)
    }

    /// The range that may hold `offset` of buffer `handle`: the ranges are sorted by buffer
    /// and offset and do not overlap, so it is the last one starting at or before it.
    fn search(&self, handle: u64, offset: u64) -> Option<usize> {
        self.ranges.partition_point(|r| (r.handle, r.offset) <= (handle, offset)).checked_sub(1)
    }

    fn word(&self, handle: u64, offset: u64) -> u32 {
        let inside = |r: &Range| r.handle == handle && offset >= r.offset && offset+4 <= r.offset+r.bytes;
        let hint = self.hint.get();
        let found = self.ranges.get(hint).filter(|r| inside(r)).map(|_| hint)
            .or_else(|| self.search(handle, offset).filter(|&i| inside(&self.ranges[i])));
        let Some(i) = found else { return 0; };
        self.hint.set(i);
        let r = &self.ranges[i];
        self.words.word(r.first+((offset-r.offset)/4) as usize)
    }

    /// The rectangle at byte `offset` of buffer `handle`, from the copy.
    fn rect(&self, handle: u64, offset: u64) -> [i32; 4] {
        let inside = |r: &Range| r.handle == handle && offset >= r.offset && offset + 16 <= r.offset + r.bytes;
        let hint = self.hint.get();
        let found = [hint, hint + 1]
            .into_iter()
            .find(|&i| self.ranges.get(i).is_some_and(inside))
            .or_else(|| self.search(handle, offset).filter(|&i| inside(&self.ranges[i])));
        let Some(i) = found else { return [0; 4] };
        self.hint.set(i);
        let r = &self.ranges[i];
        let w = r.first + ((offset - r.offset) / 4) as usize;
        [0, 1, 2, 3].map(|k| self.words.word(w + k) as i32)
    }
}

/// A translated submission's command buffers, in its backend's form.
enum Chunks {
    Virgl(Vec<WordBuf>),
    Svga(Vec<svga::encode::Chunk>),
    #[cfg(target_arch = "x86_64")]
    Gk208(Vec<crate::gk208::adapter::EncodedDraw>),
}

/// Native destination snapshots and submission-owned crossing inputs. Storage
/// references in device chunks retain these images across uncertain publication/reset.
#[cfg(target_arch = "x86_64")]
struct NativeScratch {
    targets: [Option<crate::gk208::encode::Target>; 3],
    holds: Vec<crate::gk208::resource::Hold>,
    cached: Vec<Arc<NativeScratch>>,
}
#[cfg(target_arch = "x86_64")]
impl Drop for NativeScratch {
    fn drop(&mut self) {
        let owned = self.targets.map(|t| t.map(|t| t.id).filter(|id|
            !self.cached.iter().any(|s| s.targets.iter().flatten().any(|t| t.id == *id))));
        if owned.iter().any(Option::is_some) || !self.holds.is_empty() {
            crate::gk208::resource::retire_blend_staging(owned, &mut self.holds);
        }
    }
}
#[cfg(target_arch = "x86_64")]
fn native_blend_scratch(tgid: u64, sizes: [[u32; 2]; 2]) -> Result<NativeScratch, i64> {
    let _cost = crate::gk208::cost::phase(crate::gk208::cost::Slot::ScratchPrepare);
    let mut scratch = NativeScratch { targets: [None; 3], holds: Vec::new(), cached: Vec::new() };
    for (format, [width, height]) in sizes.into_iter().enumerate() {
        if width == 0 || height == 0 { continue; }
        let layout = crate::gk208::resource::Layout::new(width, height, 4).map_err(|_| ENOMEM)?;
        // Reserve before allocation. The registry keeps this guard even when
        // mapping or later invalidation fails, independently of Sub's lifetime.
        let charge = Arc::try_new(Charge::new(tgid, layout.allocation_bytes(), true)?).map_err(|_| ENOMEM)?;
        let (target, hold) = crate::gk208::resource::blend_staging(
            format as u32, width, height, charge).map_err(|_| EIO)?;
        scratch.targets[format] = Some(target);
        scratch.holds.push(hold);
    }
    Ok(scratch)
}

/// Reuse destination storage at the target's size. Submission references and
/// device holds keep an old snapshot alive if a larger plan replaces it.
#[cfg(target_arch = "x86_64")]
fn native_cached_blend_scratch(tgid: u64, sizes: [[u32; 2]; 2], written: &[u32]) -> Result<NativeScratch, i64> {
    let mut scratch = NativeScratch { targets: [None; 3], holds: Vec::new(), cached: Vec::new() };
    for (slot, [width, height]) in sizes.into_iter().enumerate() {
        if width == 0 || height == 0 { continue; }
        let (id, width, height, cached) = with_core(|c| {
            let id = *written.iter().find(|id| c.resources.get(id).is_some_and(|r| r.format == slot as u32)).ok_or(EIO)?;
            let r = c.resources.get(&id).ok_or(EIO)?;
            let width = width.max(r.width);
            let height = height.max(r.height);
            let cached = r.native_blend_scratch.iter().find(|s| s.targets[slot]
                .is_some_and(|t| t.width >= width && t.height >= height)).cloned();
            Ok::<_, i64>((id, width, height, cached))
        }).ok_or(EIO)??;
        let cached = match cached {
            Some(s) => s,
            None => {
                let mut sizes = [[0; 2]; 2];
                sizes[slot] = [width, height];
                let new = Arc::try_new(native_blend_scratch(tgid, sizes)?).map_err(|_| ENOMEM)?;
                let mut replacement = Vec::new();
                replacement.try_reserve_exact(1).map_err(|_| ENOMEM)?;
                replacement.push(new.clone());
                // Allocation and quota reservation run outside the core lock.
                let (chosen, old) = with_core(|c| {
                    let r = c.resources.get_mut(&id).ok_or(EIO)?;
                    if let Some(s) = r.native_blend_scratch.iter().find(|s| s.targets[slot]
                        .is_some_and(|t| t.width >= width && t.height >= height)) {
                        return Ok((s.clone(), Vec::new()));
                    }
                    let old = core::mem::replace(&mut r.native_blend_scratch, replacement);
                    Ok::<_, i64>((new.clone(), old))
                }).ok_or(EIO)??;
                drop(old);
                chosen
            }
        };
        scratch.cached.try_reserve(1).map_err(|_| ENOMEM)?;
        scratch.targets[slot] = cached.targets[slot];
        scratch.cached.push(cached);
    }
    Ok(scratch)
}

/// Use the same submission owner and fence holds as destination snapshots.
#[cfg(target_arch = "x86_64")]
fn native_spans(tgid: u64, scratch: &mut NativeScratch, data: &crate::gk208::encode::Spans) -> Result<(), i64> {
    let layout = crate::gk208::resource::Layout::new(data.width, data.height, 4).map_err(|_| ENOMEM)?;
    // The registry retains both the tiled image and its attached DMA source.
    // Their combined reservation follows the same fence/reset holds.
    let backing_bytes = (u64::from(layout.pitch) * u64::from(data.height)).next_multiple_of(PAGE as u64);
    let bytes = layout.allocation_bytes().checked_add(backing_bytes).ok_or(ENOMEM)?;
    let charge = Arc::try_new(Charge::new(tgid, bytes, true)?).map_err(|_| ENOMEM)?;
    let (target, hold) = crate::gk208::resource::span_staging(data, charge)
        .map_err(|e| if e == "native crossing upload backing allocation" { ENOMEM } else { EIO })?;
    scratch.targets[2] = Some(target);
    scratch.holds.push(hold);
    Ok(())
}

/// Fixed native warm-up inputs owned by the context. Use the same charged
/// scratch allocator and CE upload as client work, under the creating caller's
/// interruptible waits. No rendering or PROBE_INT program is warmed here.
#[cfg(target_arch = "x86_64")]
fn native_warm_scratch(tgid: u64) -> Result<NativeScratch, i64> {
    use crate::gk208::{encode as native, resource};
    let mut scratch = native_blend_scratch(tgid, [[1, 1], [0, 0]])?;
    let layout = resource::Layout::new(1, 1, 1).map_err(|_| ENOMEM)?;
    let charge = Arc::try_new(Charge::new(tgid, layout.allocation_bytes(), true)?).map_err(|_| ENOMEM)?;
    let (mask, hold) = resource::blend_staging(format::R8, 1, 1, charge).map_err(|_| EIO)?;
    scratch.targets[1] = Some(mask);
    scratch.holds.push(hold);
    native_spans(tgid, &mut scratch, &native::warm_spans().map_err(|_| ENOMEM)?)?;
    Ok(scratch)
}

/// One asynchronous native catalogue step. Prepared chunks retain their inputs
/// through the destination copy and native draw release.
#[cfg(target_arch = "x86_64")]
fn native_warm(ctx: u32, target: u32, source: u32, pipe: u32)
    -> Result<Vec<crate::gk208::adapter::EncodedDraw>, i64> {
    use crate::gk208::encode as native;
    let target = native::target(target, format::B8G8R8A8).ok_or(EIO)?;
    let source = native::target(source, format::B8G8R8A8).ok_or(EIO)?;
    let inputs = with_core(|c| c.contexts.get(&ctx)?.native_warm_scratch.as_ref().map(|s| s.targets))
        .flatten().ok_or(EIO)?;
    let source = if pipe == abi::pipeline::BITMAP_TEXT { inputs[1].ok_or(EIO)? } else { source };
    native::warm(target, source, inputs[0], inputs[2], pipe).ok_or(ENOMEM)
}

/// The view's handles with the snapshot's buffer contents.
struct Resolved<'a> {
    view: &'a View,
    snap: &'a Snapshot,
    #[cfg(target_arch = "x86_64")]
    native_scratch: core::cell::Cell<[Option<crate::gk208::encode::Target>; 3]>,
}

/// The VirGL format of a BGL format.
fn virgl_format(f: u32) -> u32 {
    match f {
        format::R8G8B8A8 => wire::format::R8G8B8A8_UNORM,
        format::R8 => wire::format::R8_UNORM,
        _ => wire::format::B8G8R8A8_UNORM,
    }
}

impl Resolver for Resolved<'_> {
    fn target(&self, handle: u64) -> Option<TargetInfo> {
        let e = self.view.get(handle).filter(|e| !e.sample_only)?;
        (e.kind == kind::TARGET).then_some(TargetInfo { width: e.width, height: e.height, invalid: e.invalid, format: e.format })
    }

    fn source(&self, handle: u64) -> Option<stream::SourceInfo> {
        let e = self.view.get(handle)?;
        matches!(e.kind, kind::TARGET | kind::TEXTURE)
            .then_some(stream::SourceInfo { width: e.width, height: e.height, format: e.format, invalid: e.invalid })
    }

    fn buffer_size(&self, handle: u64) -> Option<u64> {
        let e = self.view.get(handle)?;
        (e.kind == kind::BUFFER).then_some(e.size)
    }

    fn buffer_rect(&self, handle: u64, offset: u64) -> [i32; 4] {
        self.snap.rect(handle, offset)
    }

    fn buffer_word(&self, handle:u64, offset:u64)->u32 { self.snap.word(handle,offset) }
}

#[cfg(target_arch = "x86_64")]
impl crate::gk208::encode::Bindings for Resolved<'_> {
    fn render_target(&self, handle: u64) -> Option<crate::gk208::encode::Target> {
        let e = self.view.get(handle).filter(|e| !e.sample_only && e.kind == kind::TARGET)?;
        crate::gk208::encode::target(e.id,e.format)
    }
    fn blend_scratch(&self, format: u32) -> Option<crate::gk208::encode::Target> {
        self.native_scratch.get()[..2].iter().copied().flatten().find(|t| t.format == format)
    }
    fn span_texture(&self) -> Option<crate::gk208::encode::Target> {
        self.native_scratch.get()[2]
    }
    fn sampled_source(&self, handle: u64) -> Option<crate::gk208::encode::Target> {
        let e = self.view.get(handle)?;
        if !matches!(e.kind, kind::TARGET | kind::TEXTURE) { return None; }
        crate::gk208::encode::target(e.id,e.format)
    }
}

impl encode::Bindings for Resolved<'_> {
    fn target(&self, handle: u64) -> Option<encode::TargetRes> {
        let e = self.view.get(handle).filter(|e| !e.sample_only)?;
        if e.kind != kind::TARGET {
            return None;
        }
        let info = TargetInfo { width: e.width, height: e.height, invalid: e.invalid, format: e.format };
        Some(encode::TargetRes { id: e.id, format: virgl_format(e.format), info })
    }

    fn source(&self, handle: u64) -> Option<encode::SourceRes> {
        let e = self.view.get(handle)?;
        matches!(e.kind, kind::TARGET | kind::TEXTURE)
            .then_some(encode::SourceRes { id: e.id, format: virgl_format(e.format), width: e.width, height: e.height })
    }

    fn buffer_rect(&self, handle: u64, offset: u64) -> [i32; 4] {
        self.snap.rect(handle, offset)
    }

    fn buffer_word(&self, handle:u64, offset:u64)->u32 { self.snap.word(handle,offset) }
}

/// The resources a validated stream names: written targets, every resource, full clears.
fn named(words: &WordBuf, view: &View) -> Result<(Vec<u32>, Vec<u32>, Vec<u32>, Option<u32>), i64> {
    let mut written = Vec::new();
    let mut all = Vec::new();
    let mut whole = Vec::new();
    // Each list contains only distinct resource IDs from this view.
    written.try_reserve_exact(view.entries.len()).map_err(|_| ENOMEM)?;
    all.try_reserve_exact(view.entries.len()).map_err(|_| ENOMEM)?;
    whole.try_reserve_exact(view.entries.len()).map_err(|_| ENOMEM)?;
    let mut last_written = None;
    let mut target = None;
    let mut whole_clip = true;
    let mut size = [0u32; 2];
    let mut at = 0;
    while at < words.len() {
        let code = words.word(at);
        let len = words.word(at + 1) as usize;
        let handle = |i: usize| words.word(at + i) as u64 | (words.word(at + i + 1) as u64) << 32;
        let add = |list: &mut Vec<u32>, id: u32| {
            if !list.contains(&id) {
                list.push(id);
            }
        };
        let found = match code {
            stream::cmd::BEGIN => view.get(handle(2)).map(|e| e.id),
            stream::cmd::DRAW_BUFFER => view.get(handle(4)).map(|e| e.id),
            stream::cmd::DRAW_SAMPLED => view.get(handle(3)).map(|e| e.id),
            stream::cmd::COPY => view.get(handle(2)).map(|e| e.id),
            _ => None,
        };
        if code == stream::cmd::BEGIN {
            target = found;
            whole_clip = true;
            if let Some(e) = view.get(handle(2)) {
                size = [e.width, e.height];
            }
        } else if code == stream::cmd::SCISSOR {
            let r = [2, 3, 4, 5].map(|k| words.word(at + k) as i32);
            whole_clip = stream::clipped(
                [0, 0, size[0] as i32, size[1] as i32],
                size[0],
                size[1],
                Some(r),
            ) == Some([0, 0, size[0], size[1]]);
        } else if code == stream::cmd::CLEAR && whole_clip {
            if let Some(id) = target {
                add(&mut whole, id);
            }
        } else if code == stream::cmd::COPY {
            // A copy writes its destination, the whole of it when its clipped rectangle is.
            if let (Some(src), Some(dst)) = (view.get(handle(2)), view.get(handle(8))) {
                add(&mut written, dst.id);
                last_written = Some(dst.id);
                add(&mut all, dst.id);
                let r = [4, 5, 6, 7, 10, 11].map(|k| words.word(at + k));
                if let Some([_, _, w, h, dx, dy]) = stream::copy_clip(r, [src.width, src.height], [dst.width, dst.height]) {
                    if dx == 0 && dy == 0 && w == dst.width && h == dst.height {
                        add(&mut whole, dst.id);
                    }
                }
            }
        }
        if code == abi::draw::COMMAND {
            for k in [4,6] {
                if let Some(e)=view.get(handle(k)) {add(&mut all,e.id);}
            }
        }
        let writes = (code == abi::draw::COMMAND && words.word(at+9)>0)
            || code == stream::cmd::CLEAR
            || code == stream::cmd::PROBE
            || (code == stream::cmd::DRAW && words.word(at + 4) > 0)
            || (code == stream::cmd::DRAW_BUFFER && words.word(at + 7) > 0)
            || (code == stream::cmd::DRAW_SAMPLED && words.word(at + 5) > 0);
        if writes {
            if let Some(id) = target {
                add(&mut written, id);
                last_written = Some(id);
            }
        }
        if let Some(id) = found {
            add(&mut all, id);
        }
        at += len.max(2);
    }
    Ok((written, all, whole, last_written))
}

/// Read-only validator view for point 24's planted pipeline modifier.
struct ProfileWords<'a> {
    words: &'a WordBuf,
    filtered: Option<usize>,
}
impl stream::Words for ProfileWords<'_> {
    fn len(&self) -> usize {
        self.words.len()
    }
    fn word(&self, i: usize) -> u32 {
        self.words.word(i)
            | if self.filtered == Some(i) {
                0x8000_0000
            } else {
                0
            }
    }
}

fn reserve_profile_violation(
    words: &WordBuf,
) -> Option<(usize, u32, crate::test_control::Reservation<'static>)> {
    if !crate::test_control::enabled() {
        return None;
    }
    let (mut at, mut index) = (0usize, 0u32);
    while words.len() - at >= 2 {
        let code = words.word(at);
        let len = words.word(at + 1) as usize;
        if len < 2 || len > words.len() - at {
            return None;
        }
        if matches!(
            code,
            stream::cmd::DRAW | stream::cmd::DRAW_BUFFER | stream::cmd::DRAW_SAMPLED | abi::draw::COMMAND
        ) && len >= 3
        {
            if let Some(point) = crate::test_control::reserve(test_point::PROFILE_VIOLATION, 0) {
                return Some((at + 2, index, point));
            }
        }
        at += len;
        index += 1;
    }
    None
}

fn op_submit(arg: u64, len: u64, #[cfg(target_arch = "x86_64")] trace: Option<&SubmitTrace>) -> Result<u64, i64> {
    #[cfg(target_arch = "x86_64")]
    let _copy = trace.map(|t| t.scope(SubmitPhase::Copy));
    let mut a: abi::Submit = read_arg(arg, len)?;
    if a.fence != 0 || a.error_index != 0 || a.error != 0 || a.estimate != 0 || a.reserved != [0; 2] {
        return Err(EINVAL);
    }
    let tgid = caller()?;
    submit_stream(tgid, &mut a, None, &|a| write_arg(arg, a), #[cfg(target_arch = "x86_64")] trace)
}

/// A source alias of window composition (414 op 19, ruling B13): a handle private to one
/// submission, naming another process's committed window target only as a source.
#[derive(Clone)]
struct Alias {
    handle: u64,
    id: u32,
    #[cfg(target_arch = "x86_64")]
    pin: Arc<crate::window::present::Pin>,
}

/// What window composition adds to a submission: its source aliases, a check of the
/// validated stream that runs before anything is admitted or sent, whether the submission
/// carries test point 27's undefined command (`backend-error`'s device failure), and its
/// displayed destination, the target test point 22 plants on when armed for any target.
struct Extra<'a> {
    aliases: &'a [Alias],
    check: &'a mut dyn FnMut(&WordBuf, &View) -> Result<(), i64>,
    device_error: bool,
    destination: u32,
}

/// `SUBMIT` of the stream `a` names for `tgid`: validate, translate and queue it. `out`
/// publishes `a` to the caller: its validation diagnostics before a refusal, and its fence
/// and estimate after queueing.
/// Reserve the control across fallible preparation. An unsupported backend
/// has executed no device command and must not count the one-shot as fired.
fn prepare_device_error(extra: bool, tag: Tag, ctx: u32, fence: u64)
    -> Result<(Option<Request>, Option<crate::test_control::Reservation<'static>>), i64> {
    let point = if extra { None } else { crate::test_control::reserve(test_point::DEVICE_ERROR, 0) };
    let request = if extra || point.is_some() {
        Some(dev::undefined_command(tag, ctx, fence).ok_or(ENOSYS)?)
    } else { None };
    Ok((request, point))
}

fn submit_stream(tgid: u64, a: &mut abi::Submit, mut extra: Option<Extra<'_>>, out: &dyn Fn(&abi::Submit) -> Result<(), i64>, #[cfg(target_arch = "x86_64")] trace: Option<&SubmitTrace>) -> Result<u64, i64> {
    #[cfg(target_arch = "x86_64")]
    let mut phase = trace.map(|t| t.scope(SubmitPhase::Copy));
    let aliases: &[Alias] = extra.as_ref().map_or(&[], |e| e.aliases);
    let alias = |rid: &u32| aliases.iter().any(|x| x.id == *rid);
    let refuse = |a: &mut abi::Submit, index: u32, error: u32, errno: i64| -> Result<u64, i64> {
        a.error_index = index;
        a.error = error;
        out(a)?;
        Err(errno)
    };
    if a.length == 0 || a.length % 4 != 0 || a.length > limits::STREAM_BYTES {
        return refuse(a, 0, stream::error::STREAM_LENGTH, EINVAL);
    }
    let id = with_core(|c| match c.ctx_of(tgid, a.context).and_then(|id| c.contexts.get(&id)) {
        None => Err(EINVAL),
        Some(ctx) if ctx.state != CtxState::Live => Err(EIO),
        Some(ctx) => Ok(ctx.id),
    })
    .ok_or(ENODEV)??;
    // The stream's copy and the buffer snapshot are charged to the process while the call
    // holds them (section 1.16); a charge that cannot be made is ENOMEM, code 22 at 0.
    let pages = |bytes: u64| bytes.div_ceil(PAGE as u64) * PAGE as u64;
    let _stream_charge = match Charge::new(tgid, pages(a.length), true) {
        Ok(c) => c,
        Err(ENOMEM) => return refuse(a, 0, stream::error::NO_MEMORY, ENOMEM),
        Err(e) => return Err(e),
    };
    let words = WordBuf::from_user(a.stream, a.length as usize)?;
    let mut view = with_core(|c| View::of(c, tgid)).ok_or(ENODEV)??;
    view.add_aliases(aliases)?;
    let snap = match Snapshot::take(&words, &view, tgid) {
        Ok(snap) => snap,
        Err(ENOMEM) => return refuse(a, 0, stream::error::NO_MEMORY, ENOMEM),
        Err(e) => return Err(e),
    };
    #[cfg(target_arch = "x86_64")]
    { drop(phase.take()); phase = trace.map(|t| t.scope(SubmitPhase::Validate)); }
    let resolved = Resolved {
        view: &view,
        snap: &snap,
        #[cfg(target_arch = "x86_64")]
        native_scratch: core::cell::Cell::new([None; 3]),
    };
    // Test point 2, `irq-hold`: this validation holds IRQs masked for 2 ms, through the
    // primitive the gauge times (section 1.16).
    if crate::test_control::take(test_point::IRQ_HOLD, 0).is_some() {
        hold_irqs_masked(2_000_000);
    }
    let injection = reserve_profile_violation(&words);
    let validation = ProfileWords {
        words: &words,
        filtered: injection.as_ref().map(|(word, _, _)| *word),
    };
    let plan = match stream::validate(&validation, &resolved) {
        Ok(plan) => plan,
        Err(r) => {
            if let Some((_, index, point)) = injection {
                if index == r.index && r.error == stream::error::FILTERED_SAMPLER {
                    point.fire();
                }
            }
            let errno = if r.is_work_limit() { EDQUOT } else if r.error == stream::error::NO_MEMORY { ENOMEM } else { EINVAL };
            return refuse(a, r.index, r.error, errno);
        }
    };
    if let Some(extra) = extra.as_mut() {
        (extra.check)(&words, &view)?;
    }
    let (written, mut named_ids, whole, last_written) = named(&words, &view)?;
    let mut published_written = Vec::new();
    let mut held = Vec::new();
    published_written.try_reserve_exact(written.len()).map_err(|_| ENOMEM)?;
    published_written.extend_from_slice(&written);
    // Point 29 can add one sampled texture, and the encoder has four private buffers.
    held.try_reserve_exact(named_ids.len().checked_add(5).ok_or(ENOMEM)?).map_err(|_| ENOMEM)?;
    named_ids.try_reserve(1).map_err(|_| ENOMEM)?;
    let mut admitted_ids = Vec::new();
    admitted_ids.try_reserve_exact(named_ids.len()).map_err(|_| ENOMEM)?;
    admitted_ids.extend_from_slice(&named_ids);
    #[cfg(target_arch = "x86_64")]
    let sampled_pins = {
        let mut pins = Vec::new();
        if dev::backend() == abi::backend::GK208 {
            pins.try_reserve_exact(aliases.len()).map_err(|_| ENOMEM)?;
            pins.extend(aliases.iter().filter(|x| named_ids.contains(&x.id)).map(|x| x.pin.clone()));
        }
        if pins.is_empty() { None } else {
            Some(Box::try_new(RetiredPins { _pins: pins, next: None }).map_err(|_| ENOMEM)?)
        }
    };
    #[cfg(target_arch = "x86_64")]
    { drop(phase.take()); phase = trace.map(|t| t.scope(SubmitPhase::Admission)); }
    // Take the context's submission slot: one sender at a time, at most four in flight.
    let mut waited = false;
    let admitted = wait_for_traced(None, true, |c| {
        let scanout_busy = display::write_blocked(c, &written);
        // An alias's window keeps its target after the client destroyed the handle.
        if named_ids.iter().any(|rid| !c.resources.get(rid).is_some_and(|r| (!r.dropped || alias(rid)) && !r.lost)) { return Some(Err(EINVAL)); }
        let Some(ctx) = c.contexts.get_mut(&id) else {
            return Some(Err(EIO));
        };
        if ctx.state != CtxState::Live || ctx.dropped {
            return Some(Err(EIO));
        }
        if scanout_busy {
            #[cfg(target_arch = "x86_64")]
            c.trace_admission(id, 5, trace);
            return None;
        }
        if written.iter().any(|rid| c.resources.get(rid).is_some_and(|r| r.window_sealed)) {
            return Some(Err(breengel_abi::errno::EBUSY as i64));
        }
        // Progress DMA has no CPU consumer. Later GPU writes can follow it;
        // ordinary CPU readbacks still exclude writes until observation finishes.
        if written.iter().any(|rid| c.resources.get(rid).is_some_and(|r| r.reading && r.progress_context.is_none())) {
            #[cfg(target_arch = "x86_64")]
            c.trace_admission(id, 6, trace);
            return None;
        }
        if ctx.inflight.len() >= limits::IN_FLIGHT {
            waited = true;
            if ctx.depth.is_some() {
                c.release_depth(id);
            }
            #[cfg(target_arch = "x86_64")]
            c.trace_admission(id, 4, trace);
            return None;
        }
        if ctx.busy {
            #[cfg(target_arch = "x86_64")]
            c.trace_admission(id, 7, trace);
            return None;
        }
        let n = ctx.issued + 1;
        if let Err(e) = c.contexts.get_mut(&id)?.reserve_fence() {
            return Some(Err(e));
        }
        for rid in &written {
            if let Some(r) = c.resources.get_mut(rid) {
                if r.accepted.try_reserve(1).is_err() { return Some(Err(ENOMEM)); }
            }
        }
        let serial = c.serial();
        let fence = c.device_fence();
        let Ok(writer) = Arc::try_new(window_targets::Writer::new(id, n, serial, fence)) else {
            return Some(Err(ENOMEM));
        };
        let ctx = c.contexts.get_mut(&id)?;
        ctx.busy = true;
        ctx.issued = n;
        for rid in &named_ids {
            let Some(r) = c.resources.get_mut(rid) else { return Some(Err(EINVAL)); };
            r.holds += 1;
        }
        for rid in &written {
            if let Some(r) = c.resources.get_mut(rid) {
                r.writers += 1;
                r.accepted.retain(|w| !w.ended());
                r.accepted.push(writer.clone());
            }
        }
        Some(Ok(writer))
    }, #[cfg(target_arch = "x86_64")] None, #[cfg(target_arch = "x86_64")] true, #[cfg(target_arch = "x86_64")] trace);
    #[cfg(target_arch = "x86_64")]
    if let Some(t) = trace { t.wait_on(None); }
    let writer = match admitted {
        Ok(Ok(writer)) => writer,
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(EINTR),
    };
    #[cfg(target_arch = "x86_64")]
    { drop(phase.take()); phase = trace.map(|t| t.scope(SubmitPhase::Setup)); }
    let release_slot = |accepted: bool| {
        with_core(|c| {
            if !accepted {
                // This admission sent no device work: a seal that already captured it must
                // treat it as cancelled, rather than as a failed accepted GPU write.
                writer.cancel();
                let abandoned = c.contexts.get_mut(&id).and_then(|ctx| {
                    let arena = ctx.vertex_arena.as_mut()?;
                    arena.ranges.release(writer.serial);
                    if !arena.accepted { ctx.vertex_arena.take() } else { None }
                });
                if let Some(arena) = abandoned { c.unhold(arena.id); }
                while let Some(rid) = c.contexts.get_mut(&id).and_then(|ctx| {
                    let at = ctx.private_scratch.iter().position(|s| !s.accepted)?;
                    Some(ctx.private_scratch.remove(at).id)
                }) {
                    c.unhold(rid);
                }
                if let Some(ctx) = c.contexts.get_mut(&id) {
                    ctx.outcomes.insert_reserved(writer.n, (fence_status::DEVICE_ERROR, 0));
                    ctx.early.insert_reserved(writer.n, ());
                    while ctx.early.remove(&(ctx.done_upto + 1)).is_some() { ctx.done_upto += 1; }
                }
                for rid in &written {
                    if let Some(r) = c.resources.get_mut(rid) {
                        r.writers = r.writers.saturating_sub(1);
                        r.accepted.retain(|w| !Arc::ptr_eq(w, &writer));
                    }
                    c.free_if_unused(*rid);
                }
                for rid in &admitted_ids { c.unhold(*rid); }
            }
            if let Some(ctx) = c.contexts.get_mut(&id) {
                ctx.busy = false;
            }
            c.settle(id);
        });
        notify();
    };
    // Each submission reserves a distinct range in the context's reusable vertex arena.
    // The batched upload precedes drawing; completion and fence publication release ranges.
    // Test point 22, `corrupt-pixel`, armed for one of the targets this submission writes
    // (or for any): that target gets one extra draw. A window composition's is its displayed
    // destination, not the persistent scene the next frames copy from.
    let mut corruption = None;
    let destination = extra.as_ref().map(|e| e.destination);
    let corrupt = view.entries.iter()
        .filter(|e| written.contains(&e.id) && destination.is_none_or(|d| d == e.id))
        .map(|e| e.handle)
        .find(|&handle| {
            corruption = crate::test_control::reserve(test_point::CORRUPT_PIXEL, handle);
            corruption.is_some()
        });
    let svga = dev::is_svga();
    let native = dev::backend() == abi::backend::GK208;
    // A viewport per rectangle costs more commands on large streams. Short Parallels
    // streams use immutable vertices; mutable data/copy scratch still needs completion.
    let fixed_quads = platform_config::is_parallels() && !svga && !FLIP_Y && plan.drawn <= 64;
    // The SVGA3D DX translation makes its own vertex, constant, data and scratch surfaces.
    let vertex_range = match if native || svga || fixed_quads { Ok(None) } else { vertex_buffer_for(tgid, id, writer.serial, encode::vertex_bytes(plan.drawn + u64::from(corrupt.is_some()))) } {
        Ok(vb) => vb,
        Err(e) => {
            release_slot(false);
            return if e == ENOMEM { refuse(a, 0, stream::error::NO_MEMORY, ENOMEM) } else { Err(e) };
        }
    };
    let vertex_buffer = vertex_range.map(|(rid, _, _)| rid);
    // The submission's scratch textures for copies within one target that overlap
    // (`docs/gui/gpu.md` section 1.3), one per target format, sized for its largest.
    // Native plan.scratch is provisioned below through its resource owner.
    let mut copy_scratch = [0u32; 2];
    for (slot, [w, h]) in plan.scratch.into_iter().enumerate() {
        if w == 0 || h == 0 || svga || native {
            continue;
        }
        match scratch_for(tgid, id, slot as u32, w, h) {
            Ok(rid) => copy_scratch[slot] = rid,
            Err(e) => {
                with_core(|c| {
                    for rid in vertex_buffer.into_iter().chain(copy_scratch.into_iter().filter(|&r| r != 0)) {
                        c.unhold(rid);
                    }
                });
                release_slot(false);
                return Err(e);
            }
        }
    }
    let data_width = with_core(|c| c.caps.max_width).unwrap_or(0).min(16384);
    let data_width = 1u32 << (31-data_width.leading_zeros());
    let data_texture = if plan.data_bytes > 0 && !svga && !native {
        match scratch_for(tgid, id, 2, data_width, (plan.data_bytes/4).div_ceil(data_width)) {
            Ok(rid)=>rid,
            Err(e)=>{
                with_core(|c|for rid in vertex_buffer.into_iter().chain(copy_scratch.into_iter().filter(|&r|r!=0)){c.unhold(rid);});
                release_slot(false);return Err(e);
            }
        }
    } else {0};
    let extras = [vertex_buffer.unwrap_or(0), copy_scratch[0], copy_scratch[1], data_texture];
    let drop_vertex_buffer = || {
        with_core(|c| {
            for rid in extras.into_iter().filter(|&rid| rid != 0) {
                c.unhold(rid);
            }
        });
    };
    // The context's busy slot serializes object allocation; translation can allocate
    // and process a large stream without holding the global core lock.
    let state = with_core(|c| {
        let ctx = c.contexts.get(&id).ok_or(EIO)?;
        Ok::<_, i64>((
            ctx.objects.try_copy().ok_or(ENOMEM)?,
            ctx.dx.try_copy().ok_or(ENOMEM)?,
            ctx.vb,
            ctx.scratch,
            ctx.scratch_texture,
        ))
    }).unwrap_or(Err(ENODEV));
    let (mut objects, mut dx_objects, default_vb, scratch, scratch_texture) = match state {
        Ok(state) => state,
        Err(e) => {
            drop_vertex_buffer();
            release_slot(false);
            return Err(e);
        }
    };
    let stale = (|| {
        let private_ids = with_core(|c| -> Result<Vec<u32>, i64> {
            let mut ids = Vec::new();
            if let Some(ctx) = c.contexts.get(&id) {
                ids.try_reserve_exact(ctx.private_scratch.len()).map_err(|_| ENOMEM)?;
                ids.extend(ctx.private_scratch.iter().map(|s| s.id));
            }
            Ok(ids)
        }).ok_or(ENODEV)??;
        let keeps = |rid: &u32| *rid != scratch && *rid != scratch_texture && !view.has_id(*rid) && !private_ids.contains(rid);
        let mut stale = Vec::new();
        let mut append = |rid| {
            stale.try_reserve(1).map_err(|_| ENOMEM)?;
            stale.push(rid);
            Ok::<_, i64>(())
        };
        if svga {
            dx_objects.resources().filter(keeps).try_for_each(&mut append)?;
        } else {
            objects.resources().filter(keeps).try_for_each(&mut append)?;
        }
        Ok::<_, i64>(stale)
    })();
    let stale = match stale {
        Ok(stale) => stale,
        Err(e) => {
            drop_vertex_buffer();
            release_slot(false);
            return Err(e);
        }
    };
    let mut suppression = None;
    let mut suppress = None;
    let mut swapping = None;
    let mut swap = None;
    let mut target = None;
    let mut at = 0;
    while at < words.len() {
        match words.word(at) {
            stream::cmd::BEGIN => {
                target = Some(words.word(at + 2) as u64 | (words.word(at + 3) as u64) << 32)
            }
            stream::cmd::DRAW | stream::cmd::DRAW_BUFFER if suppression.is_none() => {
                if let Some(handle) = target {
                    suppression = crate::test_control::reserve(test_point::SUPPRESS_DRAW, handle);
                    if suppression.is_some() { suppress = Some(handle); }
                }
            }
            // Test point 29, `wrong-texture`: the next DRAW_SAMPLED of the texture it is armed
            // for samples another of the process's live textures, the first created; a process
            // with one texture leaves the point armed.
            stream::cmd::DRAW_SAMPLED if swapping.is_none() && target.is_some() => {
                let named = words.word(at + 3) as u64 | (words.word(at + 4) as u64) << 32;
                let own = view.get(named).map(|e| e.id);
                let other = view.entries.iter()
                    .filter(|e| e.kind == kind::TEXTURE && Some(e.id) != own)
                    .min_by_key(|e| e.id);
                if let Some(e) = other {
                    swapping = crate::test_control::reserve(test_point::WRONG_TEXTURE, named);
                    if swapping.is_some() {
                        swap = Some((at, encode::SourceRes { id: e.id, format: virgl_format(e.format), width: e.width, height: e.height }));
                    }
                }
            }
            _ => {}
        }
        at += words.word(at + 1) as usize;
    }
    let translate = |enc: &mut encode::Enc, objects: &mut encode::Objects| {
        if fixed_quads { enc.fixed_quads(); }
        encode::forget_surfaces(enc, objects, &stale);
        encode::translate_at(enc, objects, &words, &resolved, encode::Extras {
            vertex_buffer: vertex_buffer.unwrap_or(default_vb),
            scratch: copy_scratch,
            data: data_texture,
            data_width,
            flip_y: FLIP_Y,
            corrupt,
            suppress,
            swap,
        }, if fixed_quads { encode::FIXED_QUAD_OFFSET } else { vertex_range.map_or(0, |(_, offset, _)| offset) });
        // Immutable geometry does not protect the reused coverage and copy textures.
        if platform_config::is_parallels()
            && (!fixed_quads || data_texture != 0 || copy_scratch.iter().any(|&rid| rid != 0)) {
            if let Some(target) = last_written.and_then(|id| view.entries.iter().find(|e| e.id == id)) {
                enc.completion_read(target.id, (target.width * 4).next_multiple_of(256));
            }
        }
    };
    let dx_extras = || svga::encode::Extras { scratch: plan.scratch, data_width, corrupt, suppress, swap };
    // Count surface bytes, then size the complete device buffers including the surfaces'
    // lifecycle packets. Reserve the charge before allocating their backing.
    #[cfg(target_arch = "x86_64")]
    let mut native_scratch = None;
    #[cfg(target_arch = "x86_64")]
    let mut native_probe_mask = 0;
    let native_chunks = if native {
        #[cfg(target_arch = "x86_64")]
        {
            if let Some(r) = crate::gk208::encode::pipeline_refusal(&words) {
                release_slot(false);
                return refuse(a, r.index, r.error, EINVAL);
            }
            let prepared = (|| {
                // Reserve payload and bounded method storage before translating.
                let bytes = crate::gk208::encode::reservation_bytes(&words, &plan, corrupt.is_some())
                    .ok_or(ENOMEM)?;
                let charge = Arc::try_new(Charge::new(tgid, bytes, true)?).map_err(|_| ENOMEM)?;
                // Native scratch uses the same validated per-format plan as the
                // virtual encoders, with native layout and retirement ownership.
                let mut scratch = native_cached_blend_scratch(tgid, plan.scratch, &written)?;
                if plan.data_bytes > 0 { crate::gk208::timing::begin_draw(tgid); }
                // The packed heap copy is temporary; reserve its padded extent
                // before allocation, separately from the retained device storage.
                let _span_copy_charge = if plan.data_bytes > 0 {
                    let words = plan.data_bytes / 4;
                    let width = data_width.min(words.checked_next_power_of_two().ok_or(ENOMEM)?);
                    let bytes = u64::from(width) * u64::from(words.div_ceil(width)) * 4;
                    Some(Charge::new(tgid, bytes, true)?)
                } else { None };
                let data = {
                    let _cost = crate::gk208::cost::phase(crate::gk208::cost::Slot::Pack);
                    let _timing = crate::gk208::timing::phase(100);
                    crate::gk208::encode::pack_spans(&words, &resolved, data_width)
                        .map_err(|e| if e == "native crossing allocation" || e == crate::gk208::encode::NO_MEMORY { ENOMEM } else { EINVAL })?
                };
                if let Some(data) = data {
                    native_spans(tgid, &mut scratch, &data)?;
                }
                resolved.native_scratch.set(scratch.targets);
                native_scratch = Some(scratch);
                let swap = match swap {
                    Some((word, other)) => {
                        let e = view.entries.iter().find(|e| e.id == other.id).ok_or(EINVAL)?;
                        Some((word, crate::gk208::encode::target(e.id, e.format).ok_or(EINVAL)?))
                    }
                    None => None,
                };
                let translating_submit = trace.map(|t| t.scope(SubmitPhase::Translate));
                let cost_translate = crate::gk208::cost::phase(crate::gk208::cost::Slot::Translate);
                let translating = crate::gk208::timing::phase(110);
                let encoding_submit = trace.map(|t| t.scope(SubmitPhase::TranslateEncode));
                let mut frame = crate::gk208::encode::translate_resident_traced(&words, &resolved,
                    crate::gk208::encode::Extras { corrupt, suppress, swap }, trace).map_err(|e| if e == crate::gk208::encode::NO_MEMORY { ENOMEM } else { EINVAL })?;
                drop(encoding_submit);
                native_probe_mask = frame.probe_mask;
                let compact_submit = trace.map(|t| t.scope(SubmitPhase::TranslateCompact));
                frame.compact().map_err(|e| if e == crate::gk208::encode::NO_MEMORY { ENOMEM } else { EINVAL })?;
                drop(compact_submit);
                let batch_submit = trace.map(|t| t.scope(SubmitPhase::TranslateBatch));
                frame.batch_draws(1400).map_err(|_| ENOMEM)?;
                drop(batch_submit);
                drop(translating);
                drop(cost_translate);
                drop(translating_submit);
                let _preparing_submit = trace.map(|t| t.scope(SubmitPhase::FramePrepare));
                let _cost = crate::gk208::cost::phase(crate::gk208::cost::Slot::FramePrepare);
                let _timing = crate::gk208::timing::phase(111);
                let allocating = trace.map(|t| t.scope(SubmitPhase::FrameAlloc));
                let backing = Arc::try_new(Pages::new(frame.data.len().div_ceil(PAGE)).ok_or(ENOMEM)?).map_err(|_| ENOMEM)?;
                if let Some(t) = trace { t.bytes(crate::gk208::timing::submit_cost::Bytes::FrameZero, backing.bytes() as u64); }
                drop(allocating);
                {
                    let _copying = trace.map(|t| t.scope(SubmitPhase::FrameCopy));
                    backing.write(0,&frame.data);
                    if let Some(t) = trace { t.bytes(crate::gk208::timing::submit_cost::Bytes::Frame, frame.data.len() as u64); }
                }
                {
                    let _maintaining = trace.map(|t| t.scope(SubmitPhase::FrameMaintain));
                    backing.maintain(0,frame.data.len(),false);
                }
                let _building = trace.map(|t| t.scope(SubmitPhase::FrameBuild));
                let chunks = crate::gk208::encode::prepare_traced(frame,backing,trace).map_err(|_| ENOMEM)?;
                Ok::<_,i64>((charge,Some(Chunks::Gk208(chunks))))
            })();
            match prepared {
                Ok(chunks) => Some(chunks),
                Err(e) => { release_slot(false); return Err(e); }
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        { release_slot(false); return Err(ENODEV); }
    } else { None };
    let (chunk_charge, chunks) = if let Some(chunks) = native_chunks {
        chunks
    } else if svga {
        let sized = dx_objects.try_copy().and_then(|mut objects| {
            svga::encode::translate(&mut objects, &stale, &words, &resolved, dx_extras(), None, None)
        });
        let Some((sized, _)) = sized else {
            release_slot(false);
            return refuse(a, 0, stream::error::NO_MEMORY, ENOMEM);
        };
        // Surface sizes are known now. Recount with their definitions, uploads and
        // destruction present, so chunk boundaries match the allocation pass.
        let sized = dx_objects.try_copy().and_then(|mut objects| {
            svga::encode::translate(&mut objects, &stale, &words, &resolved,
                dx_extras(), None, Some(sized.sizes))
        });
        let Some((sized, _)) = sized else {
            release_slot(false);
            return refuse(a, 0, stream::error::NO_MEMORY, ENOMEM);
        };
        let charge = match Charge::new(tgid, sized.sizes.bytes(), true).and_then(|charge| Arc::try_new(charge).map_err(|_| ENOMEM)) {
            Ok(charge) => charge,
            Err(e) => {
                release_slot(false);
                return if e == ENOMEM { refuse(a, 0, stream::error::NO_MEMORY, ENOMEM) } else { Err(e) };
            }
        };
        let translated = svga::encode::Backing::allocate(&sized.sizes)
            .and_then(|backing| svga::encode::translate(&mut dx_objects, &stale, &words, &resolved, dx_extras(), Some(backing), None));
        let Some((out, _)) = translated else {
            release_slot(false);
            return refuse(a, 0, stream::error::NO_MEMORY, ENOMEM);
        };
        (charge, Some(Chunks::Svga(out.chunks)))
    } else {
        // Size first-use programs and user commands before sending either.
        // The sizing object state includes the programs the warm-up will create.
        let Some(mut sized_objects) = objects.try_copy() else {
            drop_vertex_buffer();
            release_slot(false);
            return refuse(a, 0, stream::error::NO_MEMORY, ENOMEM);
        };
        let warm_bytes = (|| -> Result<u64, i64> {
            let mut bytes = 0u64;
            let mut at = 0;
            while at < words.len() {
                if words.word(at) == stream::cmd::PROBE
                    && sized_objects.probe[words.word(at + 2) as usize].1 == 0 {
                    let mut enc = encode::Enc::size_only();
                    encode::warm_probe(&mut enc, &mut sized_objects, default_vb, scratch, &words, at, FLIP_Y);
                    bytes = bytes.checked_add(enc.backing_bytes().ok_or(ENOMEM)?).ok_or(ENOMEM)?;
                }
                at += words.word(at + 1) as usize;
            }
            Ok(bytes)
        })();
        let mut sizing = encode::Enc::size_only();
        translate(&mut sizing, &mut sized_objects);
        let chunk_charge = match warm_bytes.and_then(|warm| {
            sizing.backing_bytes().and_then(|bytes| bytes.checked_add(warm))
                .and_then(|bytes| bytes.checked_add(pages(encode::vertex_bytes(plan.drawn + u64::from(corrupt.is_some()))))).ok_or(ENOMEM)
        }).and_then(|bytes| Charge::new(tgid, bytes, true))
            .and_then(|charge| Arc::try_new(charge).map_err(|_| ENOMEM)) {
            Ok(charge) => charge,
            Err(e) => {
                drop_vertex_buffer();
                release_slot(false);
                return if e == ENOMEM { refuse(a, 0, stream::error::NO_MEMORY, ENOMEM) } else { Err(e) };
            }
        };
        // Warm each pair separately; command backing retains the reservation even if the
        // waiter leaves while the device still owns it. Publish programs after their chunks succeed.
        let mut warm_sent = false;
        let prewarm = (|| -> Result<(), i64> {
            let mut at = 0;
            while at < words.len() {
                if words.word(at) == stream::cmd::PROBE
                    && objects.probe[words.word(at + 2) as usize].1 == 0 {
                    let mut enc = encode::Enc::new();
                    encode::warm_probe(&mut enc, &mut objects, default_vb, scratch, &words, at, FLIP_Y);
                    let chunks = enc.finish().filter(|v| !v.is_empty()).ok_or(ENOMEM)?;
                    let prepared_state = objects.try_copy().ok_or(ENOMEM)?;
                    for mut chunk in chunks {
                        chunk.charge_copy(chunk_charge.clone());
                        let (serial, fence) = with_core(|c| (c.serial(), c.device_fence())).ok_or(ENODEV)?;
                        let req = virgl::submit(Tag::Sync(serial), id, Some(fence), chunk).ok_or(ENOMEM)?;
                        warm_sent = true;
                        let done = exec_req(serial, Request::Virgl(req), id, &[default_vb, scratch, scratch_texture], &[])?;
                        if !virgl::ok(done.answer) || !done.matches_fence(fence) {
                            return Err(EIO);
                        }
                    }
                    with_core(|c| if let Some(ctx) = c.contexts.get_mut(&id) { ctx.objects = prepared_state; });
                }
                at += words.word(at + 1) as usize;
            }
            Ok(())
        })();
        if let Err(error) = prewarm {
            if warm_sent {
                // A partial shader or an interrupted fence has ambiguous device state.
                // Do not let a subsequent call bind it or reuse its object handles.
                with_core(|c| c.quarantine(id, now_ns()));
            }
            drop_vertex_buffer();
            release_slot(false);
            return Err(error);
        }
        // Command frames and device requests come only after the quota reservation.
        let mut enc = encode::Enc::new();
        translate(&mut enc, &mut objects);
        let chunks = match enc.finish() {
            Some(chunks) => Some(Chunks::Virgl(chunks)),
            None => {
                drop_vertex_buffer();
                release_slot(false);
                return refuse(a, 0, stream::error::NO_MEMORY, ENOMEM);
            }
        };
        (chunk_charge, chunks)
    };
    let made = (|| {
        if svga || native {
            return Ok(());
        }
        if let Some((rid, _, capacity)) = vertex_range.filter(|&(_, _, capacity)| capacity != 0) {
            create_private(id, rid, wire::target::BUFFER, wire::format::R8_UNORM,
                wire::bind::VERTEX_BUFFER, capacity, 1)?;
            with_core(|c| {
                if let Some(arena) = c.contexts.get_mut(&id).and_then(|ctx| ctx.vertex_arena.as_mut()) {
                    if arena.id == rid { arena.ready = true; }
                }
            });
        }
        // A new scratch texture is made at its record's size, which may exceed this
        // submission's request (`scratch_for` grows a class to its largest).
        let unmade = |rid: u32| with_core(|c| c.resources.get(&rid).filter(|r| r.lost).map(|r| (r.width, r.height))).flatten();
        for (rid, f) in copy_scratch.into_iter().zip([format::B8G8R8A8, format::R8G8B8A8]) {
            if let Some((w, h)) = (rid != 0).then(|| unmade(rid)).flatten() {
                create_private(id, rid, wire::target::TEXTURE_2D, virgl_format(f),
                    wire::bind::RENDER_TARGET | wire::bind::SAMPLER_VIEW, w, h)?;
            }
        }
        if let Some((w, h)) = (data_texture != 0).then(|| unmade(data_texture)).flatten() {
            create_private(id, data_texture, wire::target::TEXTURE_2D, wire::format::R8G8B8A8_UNORM,
                wire::bind::RENDER_TARGET | wire::bind::SAMPLER_VIEW, w, h)?;
        }
        Ok::<(), i64>(())
    })();
    if let Err(e) = made {
        with_core(|c| {
            let ctx = c.contexts.get_mut(&id);
            let failed = ctx.and_then(|ctx| {
                if ctx.vertex_arena.as_ref().is_some_and(|a| !a.ready) { ctx.vertex_arena.take() } else { None }
            });
            if let Some(arena) = failed { c.unhold(arena.id); }
        });
        drop_vertex_buffer();
        release_slot(false);
        return Err(e);
    }
    // Point 29's texture is named, held and rechecked like the stream's own resources.
    if let Some((_, other)) = swap {
        if !named_ids.contains(&other.id) {
            named_ids.push(other.id);
        }
    }
    held.extend_from_slice(&named_ids);
    held.extend(extras.into_iter().filter(|&rid| rid != 0));
    // Recheck the context and the resources after translation, then hand the whole
    // submission to the device's queue at once: nothing of a refused submission is sent,
    // and nothing of an accepted one is left unsent.
    #[cfg(target_arch = "x86_64")]
    { drop(phase.take()); phase = trace.map(|t| t.scope(SubmitPhase::Fence)); }
    let prepared = with_core(|c| -> Result<u64, i64> {
        let ctx = c.contexts.get(&id).ok_or(EINVAL)?;
        if ctx.state != CtxState::Live || !ctx.device_alive || ctx.dropped {
            return Err(EIO);
        }
        for rid in &named_ids {
            match c.resources.get(rid) {
                Some(r) if (!r.dropped || alias(rid)) && !r.lost => {}
                _ => return Err(EINVAL),
            }
        }
        let chunks = chunks.ok_or(ENOMEM)?;
        // Every chunk's chain, and test point 27's two-buffer command, fits the queue.
        if let Chunks::Virgl(chunks) = &chunks {
            if chunks.iter().any(|w| w.page_count() + 2 > c.queue_size) || c.queue_size < 2 {
                return Err(ENOMEM);
            }
        }
        // Reserve native request metadata before consuming controls or admitting work.
        // Large valid streams must return ENOMEM instead of growing an infallible Vec.
        let chunks_len = match &chunks {
            Chunks::Virgl(chunks) => chunks.len().max(1),
            Chunks::Svga(chunks) => chunks.len(),
            #[cfg(target_arch = "x86_64")]
            Chunks::Gk208(chunks) => chunks.len(),
        };
        // Include the optional fault request while preserving outstanding
        // retirement reservations.
        let count = chunks_len.checked_add(1).ok_or(ENOMEM)?;
        let mut reqs: Vec<Request> = Vec::new();
        reqs.try_reserve_exact(count).map_err(|_| ENOMEM)?;
        c.reserve_backlog(count)?;
        c.subs.try_reserve(1).map_err(|_| ENOMEM)?;
        // Test point 27, `device-error`: the chunks are followed by a fenced command of a
        // type VirtIO does not define, which the device can only refuse, and that command
        // carries the fence. Taken only once the submission is certain to be sent.
        let serial = writer.serial;
        let fence = writer.fence;
        let (error_request, error_point) = prepare_device_error(
            extra.as_ref().is_some_and(|e| e.device_error),
            Tag::Submit { ctx: id, serial, last: true }, id, fence)?;
        let forced = error_request.is_some();
        match chunks {
            Chunks::Virgl(chunks) => {
                let count = chunks.len();
                for (i, words) in chunks.into_iter().enumerate() {
                    let last = i + 1 == count && !forced;
                    reqs.push(dev::submit_virgl(Tag::Submit { ctx: id, serial, last }, id, last.then_some(fence), words).ok_or(ENOMEM)?);
                }
                if reqs.is_empty() && !forced {
                    // An empty translation still needs a fenced command to complete in order.
                    reqs.push(dev::submit_virgl(Tag::Submit { ctx: id, serial, last: true }, id, Some(fence), WordBuf::new()).ok_or(ENOMEM)?);
                }
            }
            #[cfg(target_arch = "x86_64")]
            Chunks::Gk208(chunks) => {
                let count = chunks.len();
                for (i, chunk) in chunks.into_iter().enumerate() {
                    let last = i+1 == count && !forced;
                    reqs.push(dev::submit_gk208(Tag::Submit {ctx:id,serial,last},fence,chunk));
                }
            }
            Chunks::Svga(chunks) => {
                let count = chunks.len();
                for (i, chunk) in chunks.into_iter().enumerate() {
                    let last = i + 1 == count && !forced;
                    reqs.push(dev::submit_svga(Tag::Submit { ctx: id, serial, last }, id, last.then_some(fence), chunk).ok_or(EIO)?);
                }
            }
        }
        if let Some(request) = error_request { reqs.push(request); }
        for req in &mut reqs {
            req.prepare()?;
        }
        let ctx = c.contexts.get_mut(&id).ok_or(EINVAL)?;
        // Test point 31's fence-depth mode: this context's next four answers are kept.
        if ctx.depth.is_none()
            && crate::test_control::take_if(test_point::WITHHOLD_FENCE, 0, |p| {
                p == test_point::WITHHOLD_DEPTH
            })
            .is_some()
        {
            ctx.depth = Some(Depth { left: limits::IN_FLIGHT as u32, kept: [None; limits::IN_FLIGHT] });
        }
        if let Some(d) = ctx.depth.as_mut().filter(|d| d.left > 0) {
            let index = limits::IN_FLIGHT - d.left as usize;
            d.kept[index] = Some(serial);
            d.left -= 1;
        }
        let ctx = c.contexts.get_mut(&id).ok_or(EINVAL)?;
        ctx.inflight.try_reserve(1).map_err(|_| ENOMEM)?;
        if svga {
            ctx.dx = dx_objects;
        } else {
            ctx.objects = objects;
        }
        let n = writer.n;
        let ns = ctx.ns;
        ctx.inflight.push_back(serial);
        if let Some(arena) = ctx.vertex_arena.as_mut() { arena.accepted = true; }
        for scratch in &mut ctx.private_scratch { scratch.accepted = true; }
        let count_in = |t: &mut Totals| {
            t.submissions += 1;
            t.draws += plan.draws;
            t.instances += plan.instances;
            t.area += plan.area;
            t.estimate += plan.estimate;
            if waited {
                t.ring_waits += 1;
            }
        };
        count_in(&mut ctx.totals);
        if let Some(p) = c.procs.get_mut(&tgid) { count_in(&mut p.totals); }
        for rid in named_ids.iter().filter(|rid| !admitted_ids.contains(rid)) {
            if let Some(r) = c.resources.get_mut(rid) { r.holds += 1; }
        }
        c.subs.insert_reserved(serial, Sub {
            deliberate_error: forced,
            writer: Some(writer.clone()),
            ctx: id,
            n,
            fence,
            native_fence: 0,
            sent_ns: None,
            progress_ns: None,
            error: None,
            mismatch: None,
            requests: reqs.len() as u32,
            published: false,
            result: None,
            written: published_written,
            whole,
            held,
            #[cfg(target_arch = "x86_64")]
            sampled: sampled_pins,
            present: None,
            _charge: Some(chunk_charge),
            #[cfg(target_arch = "x86_64")]
            _native_scratch: native_scratch,
            #[cfg(target_arch = "x86_64")]
            native_probe_mask,
        });
        let epoch = c.epoch;
        for mut req in reqs {
            req.admit();
            c.backlog.push_back((epoch, req));
        }
        // No fallible preparation remains: these faults now affect a queued submission.
        if let Some(point) = error_point { point.fire(); }
        if let Some(fault) = corruption { fault.fire(); }
        if let Some(fault) = suppression { fault.fire(); }
        if let Some(fault) = swapping { fault.fire(); }
        c.flush_traced(#[cfg(target_arch = "x86_64")] trace);
        Ok((ns as u64) << 32 | n as u64)
    })
    .unwrap_or(Err(ENODEV));
    release_slot(prepared.is_ok());
    let bgl_fence = match prepared {
        Ok(f) => f,
        Err(e) => {
            drop_vertex_buffer();
            return Err(e);
        }
    };
    a.fence = bgl_fence;
    a.estimate = plan.estimate;
    #[cfg(target_arch = "x86_64")]
    { let _output = trace.map(|t| t.scope(SubmitPhase::Output)); out(a)?; }
    #[cfg(not(target_arch = "x86_64"))]
    out(a)?;
    #[cfg(target_arch = "x86_64")]
    { drop(phase.take()); if let Some(t) = trace { let _ = phase.insert(t.scope(SubmitPhase::Cleanup)); } }
    Ok(0)
}

/// Reserve vertices in the context's arena. The context holds its resource until
/// destruction/replacement; each submission adds a hold through genuine completion.
/// Ruling B32 sizes the arena at [`limits::IN_FLIGHT`] times the largest recent submission:
/// it is replaced at that size when a run of small submissions shrinks it, or when a
/// submission does not fit and the arena is smaller than that; a replacement keeps the old
/// arena charged and alive for its outstanding submissions. A submission gets exact storage
/// of its own, freed when it retires, only when growing would pass the owner's quota. When
/// the arena is large enough but in-flight submissions hold its space, the submission waits
/// for one to retire (EINTR on a signal).
/// Return (resource, byte offset, capacity needing device creation, or 0 if ready).
fn vertex_buffer_for(tgid: u64, ctx: u32, serial: u64, bytes: u64) -> Result<Option<(u32, u32, u32)>, i64> {
    if bytes == 0 { return Ok(None); }
    let requested = u32::try_from(bytes).map_err(|_| ENOMEM)?;
    // Take a range of the current arena when it has room for this submission.
    let take = |c: &mut Core| -> Option<Result<(u32, u32, u32), i64>> {
        let context = c.contexts.get_mut(&ctx)?;
        if context.state != CtxState::Live || context.dropped { return Some(Err(EIO)); }
        let arena = context.vertex_arena.as_mut()?;
        let offset = arena.ranges.pin_range(serial, requested)?;
        let (rid, capacity) = (arena.id, if arena.ready { 0 } else { arena.ranges.capacity });
        let Some(r) = c.resources.get_mut(&rid) else {
            arena.ranges.release(serial);
            return Some(Err(EIO));
        };
        r.holds += 1;
        Some(Ok((rid, offset, capacity)))
    };
    let replace = |recent: u32| -> Result<(u32, u32, u32), i64> {
        let mut ranges = vertex_arena::Ranges::new(recent.into()).ok_or(ENOMEM)?;
        let offset = ranges.pin_range(serial, requested).ok_or(ENOMEM)?;
        let capacity = ranges.capacity;
        // Context ownership and this submission's access.
        private_vertex_storage(tgid, ctx, capacity, 2, Some(ranges)).map(|rid| (rid, offset, capacity))
    };
    let (recent, current) = with_core(|c| {
        let Some(arena) = c.contexts.get_mut(&ctx).and_then(|x| x.vertex_arena.as_mut()) else { return (requested, 0) };
        (arena.ranges.note(requested), arena.ranges.capacity)
    }).unwrap_or((requested, 0));
    let wanted = vertex_arena::capacity_for(recent);
    if wanted < current {
        match replace(recent) {
            Ok(range) => return Ok(Some(range)),
            Err(e) if e != ENOMEM => return Err(e),
            // A smaller arena the quota cannot hold beside the current one: keep the current.
            Err(_) => {}
        }
    }
    if let Some(range) = with_core(take).flatten() { return range.map(Some); }
    if wanted > current {
        match replace(recent) {
            Ok(range) => return Ok(Some(range)),
            Err(e) if e != ENOMEM => return Err(e),
            Err(_) => {
                let capacity = vertex_arena::exact(bytes).ok_or(ENOMEM)?;
                let rid = private_vertex_storage(tgid, ctx, capacity, 1, None)?; // this submission's access only
                return Ok(Some((rid, 0, capacity)));
            }
        }
    }
    let reserved = wait_for(None, true, |c| {
        if let Some(range) = take(c) { return Some(range); }
        let Some(context) = c.contexts.get(&ctx) else { return Some(Err(EIO)) };
        if context.vertex_arena.is_none() { return Some(Err(EIO)); }
        // Test point 31's kept answers would hold their ranges for good.
        if context.depth.is_some() { c.release_depth(ctx); }
        None
    });
    match reserved {
        Ok(range) => range.map(Some),
        Err(_) => Err(EINTR),
    }
}

/// Charge and register `capacity` bytes of context-private vertex storage with `holds`.
/// With `ranges` it becomes the context's arena, replacing (and unholding) the old one.
fn private_vertex_storage(tgid: u64, ctx: u32, capacity: u32, holds: u32, ranges: Option<vertex_arena::Ranges>) -> Result<u32, i64> {
    let charge = Charge::new(tgid, capacity as u64, true)?;
    let mut backing = Pages::none();
    backing.charge_copy(charge);
    let backing = Arc::try_new(backing).map_err(|_| ENOMEM)?;
    let unref = reserve_unref()?;
    with_core(|c| {
        if !c.contexts.get(&ctx).is_some_and(|x| x.state == CtxState::Live && !x.dropped) { return Err(EIO); }
        let rid = c.next_res;
        c.next_res += 1;
        let mut r = new_res(0, kind::BUFFER, format::B8G8R8A8, 0, 0, capacity as u64, 0, backing, c.epoch);
        r.dropped = true;
        r.lost = true;
        r.holds = holds;
        c.insert_res(rid, r, unref)?;
        if let Some(ranges) = ranges {
            let old = c.contexts.get_mut(&ctx).ok_or(EIO)?.vertex_arena.replace(VertexArena { id: rid, ready: false, accepted: false, ranges });
            if let Some(old) = old { c.unhold(old.id); }
        }
        Ok(rid)
    }).ok_or(ENODEV)?
}

/// Reuse an idle context-private copy/data texture. At most four per class can be
/// needed by the four in-flight submissions; the owner pays their page-rounded storage.
/// A submission's hold prevents reuse until device access and fence publication end.
fn scratch_for(tgid: u64, ctx: u32, class: u32, w: u32, h: u32) -> Result<u32, i64> {
    let reused = with_core(|c| {
        let context = c.contexts.get(&ctx)?;
        let rid = context.private_scratch.iter().find_map(|s| {
            let r = c.resources.get(&s.id)?;
            (s.class == class && !r.lost && r.holds == 1 && r.width >= w && r.height >= h).then_some(s.id)
        })?;
        c.resources.get_mut(&rid)?.holds += 1;
        Some(rid)
    }).flatten();
    if let Some(rid) = reused { return Ok(rid); }
    // Retire idle entries that cannot fit before growing the class. Busy entries keep
    // their submission holds and remain in the cache until they become idle. The new
    // entry takes the largest width and height the class has held, so requests whose
    // sizes vary (a run of glyphs) fit it rather than each replacing the last.
    let (w, h) = with_core(|c| {
        let Some(context) = c.contexts.get(&ctx) else { return (w, h) };
        let class_ids = || context.private_scratch.iter().filter(|s| s.class == class).map(|s| s.id);
        let (w, h) = class_ids().filter_map(|id| c.resources.get(&id))
            .fold((w, h), |(w, h), r| (w.max(r.width), h.max(r.height)));
        let mut idle = [0; limits::IN_FLIGHT];
        let mut count = 0;
        for rid in class_ids().filter(|id| c.resources.get(id).is_some_and(|r| r.holds == 1)) {
            idle[count] = rid;
            count += 1;
        }
        let idle = &idle[..count];
        if let Some(context) = c.contexts.get_mut(&ctx) {
            context.private_scratch.retain(|s| !idle.contains(&s.id));
        }
        for &rid in idle { c.unhold(rid); }
        (w, h)
    }).unwrap_or((w, h));
    let bytes = (w as u64 * 4).next_multiple_of(256).checked_mul(h as u64).ok_or(ENOMEM)?;
    let charge = Charge::new(tgid, bytes.div_ceil(PAGE as u64) * PAGE as u64, true)?;
    let mut backing = Pages::none(); backing.charge_copy(charge);
    let backing = Arc::try_new(backing).map_err(|_| ENOMEM)?;
    let unref = reserve_unref()?;
    with_core(|c| {
        let context = c.contexts.get_mut(&ctx).ok_or(EIO)?;
        if context.state != CtxState::Live || context.dropped { return Err(EIO); }
        if context.private_scratch.iter().filter(|s| s.class == class).count() >= limits::IN_FLIGHT { return Err(ENOMEM); }
        context.private_scratch.try_reserve(1).map_err(|_| ENOMEM)?;
        let rid = c.next_res; c.next_res += 1;
        let mut r = new_res(0, kind::TEXTURE, format::B8G8R8A8, w, h, 0, 0, backing, c.epoch);
        r.dropped = true; r.lost = true; r.holds = 2;
        c.insert_res(rid, r, unref)?;
        c.contexts.get_mut(&ctx).ok_or(EIO)?.private_scratch.push(PrivateScratch { id: rid, class, accepted: false });
        Ok(rid)
    }).ok_or(ENODEV)?
}

/// Start a private resource only after the submission's full quota is reserved.
fn create_private(ctx: u32, id: u32, target: u32, vformat: u32, bind: u32, w: u32, h: u32) -> Result<(), i64> {
    with_core(|c| { if let Some(r) = c.resources.get_mut(&id) { r.lost = false; } });
    exec_ok(|t| virgl::resource_create(t, id, target, vformat, bind, w, h).map(dev::Request::Virgl), 0, &[id])?;
    exec_ok(|t| dev::ctx_attach(t, ctx, id), ctx, &[id])?;
    Ok(())
}

fn op_wait(arg: u64, len: u64) -> Result<u64, i64> {
    let mut a: abi::Wait = read_arg(arg, len)?;
    if a.status != 0 || a.answer != 0 || a.reserved != [0; 2] {
        return Err(EINVAL);
    }
    let tgid = caller()?;
    let (id, n) = with_core(|c| {
        let id = c.ctx_of(tgid, a.context)?;
        let ctx = c.contexts.get(&id)?;
        let n = (a.fence & 0xFFFF_FFFF) as u32;
        // A fence names its context: another context's fence is refused.
        ((a.fence >> 32) as u32 == ctx.ns && n >= 1 && n <= ctx.issued).then_some((id, n))
    })
    .flatten()
    .ok_or(EINVAL)?;
    let deadline = now_ns().saturating_add(a.timeout_ns);
    let outcome = wait_for_completion(Some(deadline), true, CompletionWait::Fence, |c| {
        let Some(ctx) = c.contexts.get(&id) else { return Some(Err(EINVAL)) };
        (n <= ctx.done_upto).then(|| Ok(ctx.outcomes.get(&n).copied().unwrap_or((fence_status::OK, 0))))
    });
    match outcome {
        Ok(Ok((fence_status::OK, _))) => Ok(0),
        Ok(Ok((status, answer))) => {
            a.status = status;
            a.answer = answer;
            write_arg(arg, &a)?;
            Err(EIO)
        }
        Ok(Err(e)) => Err(e),
        Err(Stop::Timeout) => Err(ETIMEDOUT),
        Err(Stop::Interrupted) => Err(EINTR),
    }
}

/// Source bytes read from the caller at a time by `UPLOAD`, on the stack.
const UPLOAD_CHUNK: usize = 768;

/// `UPLOAD` (`docs/gui/gpu-abi.md`): the caller's pixels into a texture, by a fenced
/// TRANSFER_TO_HOST_3D in the named context, or bytes into a buffer's backing.
fn op_upload(arg: u64, len: u64) -> Result<u64, i64> {
    let a: abi::Upload = read_arg(arg, len)?;
    if a.reserved != 0 || !matches!(a.purpose, abi::purpose::IMAGE | abi::purpose::FIXTURE) || a.width == 0 || a.height == 0 {
        return Err(EINVAL);
    }
    let tgid = caller()?;
    let (ctx, id, rkind, fmt, extent, pitch, backing) = with_core(|c| {
        let ctx = c.ctx_of(tgid, a.context).ok_or(EINVAL)?;
        let x = c.contexts.get(&ctx).ok_or(EINVAL)?;
        if x.state != CtxState::Live || !x.device_alive || x.dropped {
            return Err(EIO);
        }
        let id = c.res_of(tgid, a.resource).ok_or(EINVAL)?;
        let r = c.resources.get(&id).ok_or(EINVAL)?;
        if !abi::upload_source::fits(a.source, r.kind, r.format) {
            return Err(EINVAL);
        }
        if r.lost {
            return Err(EIO);
        }
        let extent = if r.kind == kind::BUFFER { [r.size, 1] } else { [r.width as u64, r.height as u64] };
        Ok((ctx, id, r.kind, r.format, extent, r.pitch as u64, r.backing.clone()))
    })
    .ok_or(ENODEV)??;
    if rkind == kind::BUFFER && (a.y != 0 || a.height != 1) {
        return Err(EINVAL);
    }
    // Clip to the resource; pixels that land outside it are neither read nor written.
    let (x, y) = (a.x as u64, a.y as u64);
    if x >= extent[0] || y >= extent[1] {
        return Err(EINVAL);
    }
    let cw = (a.width as u64).min(extent[0] - x);
    let ch = (a.height as u64).min(extent[1] - y);
    let bpp = abi::upload_source::bytes(a.source) as u64;
    let stride = a.stride as u64;
    let row = cw * bpp;
    if stride < row || a.pixels_len < (ch - 1) * stride + row {
        return Err(EINVAL);
    }
    if !crate::memory::layout::is_valid_user_range(a.pixels, ((ch - 1) * stride + row) as usize) {
        return Err(EFAULT);
    }
    let count = |c: &mut Core| {
        let n = cw * ch * bpp;
        let add = |t: &mut Totals| {
            if a.purpose == abi::purpose::FIXTURE {
                t.uploads_fixture += n;
            } else {
                t.uploads_image += n;
            }
        };
        if let Some(x) = c.contexts.get_mut(&ctx) {
            add(&mut x.totals);
        }
        if let Some(p) = c.procs.get_mut(&tgid) { add(&mut p.totals); }
    };
    // Stage the clipped source rows before changing any backing or sending a request.
    // Frames count against both guest-backing quota and RLIMIT_AS for this call.
    #[cfg(target_arch = "x86_64")]
    let cost_user = crate::gk208::cost::phase(crate::gk208::cost::Slot::UserCopy);
    #[cfg(target_arch = "x86_64")]
    let cost_stage = crate::gk208::cost::phase(crate::gk208::cost::Slot::UploadStage);
    let stage = Staging::new(tgid, (row * ch) as usize)?;
    #[cfg(target_arch = "x86_64")]
    drop(cost_stage);
    for j in 0..ch {
        stage.pages.try_spans((j * row) as usize, row as usize, |done, ptr, n| {
            crate::syscall::userptr::read_user_bytes(ptr, a.pixels + j * stride + done as u64, n)
                .map_err(|_| EFAULT)
        })?;
    }
    #[cfg(target_arch = "x86_64")]
    drop(cost_user);
    // The backing is the upload's alone until its transfer has ended. Submissions of other
    // contexts that name the texture finish first: the device states no order between
    // contexts. This context's own earlier commands are ahead of the transfer in its queue.
    #[cfg(target_arch = "x86_64")]
    let cost_acquire = crate::gk208::cost::phase(crate::gk208::cost::Slot::UploadAcquire);
    let taken = wait_for(None, true, |c| {
        if c.res_of(tgid, a.resource) != Some(id) {
            return Some(Err(EINVAL));
        }
        let r = c.resources.get(&id)?;
        if r.reading || r.writers > 0 || c.subs.values().any(|s| s.ctx != ctx && s.held.contains(&id)) {
            return None;
        }
        let r = c.resources.get_mut(&id)?;
        r.reading = true;
        r.cpu_reading = true;
        Some(Ok(()))
    });
    #[cfg(target_arch = "x86_64")]
    drop(cost_acquire);
    match taken {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(EINTR),
    }
    let release = || release_cpu_read(id);
    if rkind == kind::BUFFER {
        let mut chunk = [0u8; STAGING_CHUNK];
        let mut done = 0usize;
        while done < cw as usize {
            let n = (cw as usize - done).min(STAGING_CHUNK);
            stage.pages.read(done, &mut chunk[..n]);
            backing.write(x as usize + done, &chunk[..n]);
            done += n;
        }
        with_core(count);
        release();
        return Ok(0);
    }
    // Rows into the backing at its pitch, converted into the texture's format by channel.
    #[cfg(target_arch = "x86_64")]
    let cost_convert = crate::gk208::cost::phase(crate::gk208::cost::Slot::UploadConvert);
    let tbpp = format::bytes(fmt) as u64;
    let identity = matches!((a.source, fmt),
        (abi::upload_source::B8G8R8A8, format::B8G8R8A8)
        | (abi::upload_source::R8G8B8A8, format::R8G8B8A8)
        | (abi::upload_source::R8, format::R8));
    if identity {
        for j in 0..ch {
            backing.try_spans(((y + j) * pitch + x * tbpp) as usize, row as usize, |done, dst, n| {
                stage.pages.try_spans((j * row) as usize + done, n, |at, src, count| {
                    // SAFETY: charged staging and resource backing are disjoint;
                    // each callback bounds both ends to their owned page.
                    unsafe { core::ptr::copy_nonoverlapping(src, dst.add(at), count) };
                    Ok::<(), i64>(())
                })
            })?;
        }
    } else {
        let mut input = [0u8; UPLOAD_CHUNK];
        let per = (UPLOAD_CHUNK as u64 / bpp).min(cw);
        let mut output = [0u8; UPLOAD_CHUNK * 4 / 3 + 4];
        for j in 0..ch {
            let mut px = 0u64;
            while px < cw {
                let n = per.min(cw - px);
                stage.pages.read((j * row + px * bpp) as usize, &mut input[..(n * bpp) as usize]);
                for k in 0..n as usize {
                    let at = k * bpp as usize;
                    if fmt == format::R8 {
                        output[k] = input[at];
                    } else {
                        let [b, g, r, al] = abi::upload_source::channels(a.source, &input[at..]);
                        let out = if fmt == format::R8G8B8A8 { [r, g, b, al] } else { [b, g, r, al] };
                        output[k * 4..k * 4 + 4].copy_from_slice(&out);
                    }
                }
                backing.write(((y + j) * pitch + (x + px) * tbpp) as usize, &output[..(n * tbpp) as usize]);
                px += n;
            }
        }
    }
    let offset = y * pitch + x * tbpp;
    backing.maintain(offset as usize, ((ch - 1) * pitch + cw * tbpp) as usize, false);
    #[cfg(target_arch = "x86_64")]
    drop(cost_convert);
    // Test point 30, `skip-upload-visibility`: the transfer is not sent; the upload returns
    // as a completed one.
    let skip = crate::test_control::take(test_point::SKIP_UPLOAD_VISIBILITY, a.resource).is_some();
    let device_ctx = dev::context_id(ctx);
    let native = dev::backend() == abi::backend::GK208;
    let sent = if skip && !native {
        with_core(|c| (c.serial(), 0, dev::success())).ok_or((ENODEV, 0))
    } else {
        match with_core(|c| (c.serial(), c.device_fence())) {
            None => Err((ENODEV, 0)),
            Some((serial, fence)) => {
                match dev::transfer_to_host(Tag::Sync(serial), ctx, fence, id, backing.clone(), x as u32, y as u32, cw as u32, ch as u32, offset, pitch as u32) {
                    None => Err((EIO, 0)),
                    Some(req) => {
                        #[cfg(target_arch = "x86_64")]
                        let req = {
                            let mut req = req;
                            if let Request::Gk208(request) = &mut req {
                                request.transfer_controls(crate::gk208::copy::Extras { skip, stale_fence: false });
                            }
                            req
                        };
                        #[cfg(target_arch = "x86_64")]
                        let _cost = crate::gk208::cost::phase(crate::gk208::cost::Slot::Ce);
                        match exec_req_why(serial, req, ctx, &[id], &[id]) {
                            Ok(d) if dev::ok(d.answer) && d.matches_fence(fence) => {
                                let recorded = if native { fence } else { d.echoed };
                                Ok((serial, recorded, d.answer))
                            }
                            Ok(_) => Err((EIO, serial)),
                            Err((e @ (EIO | EINTR), _)) => Err((e, serial)),
                            Err((e, _)) => Err((e, 0)),
                        }
                    }
                }
            }
        }
    };
    // The upload's result is published before its `reading` mark is released: the
    // device-access hold lasts until the fence is published (section 1.4.1, hold sets).
    let whole = cw == extent[0] && ch == extent[1];
    let result = match sent {
        Ok((serial, fence, answer)) => {
            with_core(|c| {
                if let Some(r) = c.resources.get_mut(&id) {
                    completion::finish_write(&mut r.invalid, &mut r.invalidated_by, serial, true, whole);
                    r.generation += 1;
                    r.last = Some(LastWrite { ctx, device_ctx, fence, serial, answer, kind: dev::upload_kind() });
                }
                count(c);
            });
            Ok(0)
        }
        Err((e, serial)) => {
            // A transfer refused, interrupted after queueing, or ended by a watchdog/reset leaves the
            // texture's contents unknown: it is invalid until a whole upload completes OK.
            if serial != 0 {
                with_core(|c| {
                    if let Some(r) = c.resources.get_mut(&id) {
                        completion::finish_write(&mut r.invalid, &mut r.invalidated_by, serial, false, whole);
                    }
                });
            }
            Err(e)
        }
    };
    release();
    result
}

fn op_readback(arg: u64, len: u64) -> Result<u64, i64> {
    let mut a: abi::Readback = read_arg(arg, len)?;
    if a.reason != 0 || a.failed_submission != 0 {
        return Err(EINVAL);
    }
    let tgid = caller()?;
    match read_back(tgid, &mut a, Observer::Owner, Some(arg)) {
        Ok(_) => Ok(0),
        Err(Refused::Errno(e)) => Err(e),
        Err(Refused::Eio(reason, failed)) => {
            a.reason = reason;
            a.failed_submission = failed;
            write_arg(arg, &a)?;
            Err(EIO)
        }
    }
}

/// `SCANOUT_READBACK` (syscall 414, op 22) for an observer the window layer authorized, root
/// or the compositor claimant: the whole bound scanout into `dst`, with record version 2 at
/// `record`, through the pinned-binding observation READBACK of target 0 uses, without
/// display ownership (gpu-abi.md, the window front handoff). `dst_len` holds at least the
/// current mode. Returns the observation serial, or the errno and, for EIO, its reason.
pub fn observe_scanout(dst: u64, dst_len: u64, record: u64) -> Result<u64, (i64, u32)> {
    // A kernel screen the console still owes a repaint is observed once it is drawn.
    crate::console::await_repaint();
    let _path = GpuPath::enter();
    if !matches!(with_core(|c| c.admission()), Some(Ok(()))) {
        return Err((ENODEV, readback_reason::NONE));
    }
    let tgid = caller().map_err(|e| (e, readback_reason::NONE))?;
    let mode = with_core(|c| c.display.modes[c.display.mode as usize])
        .ok_or((ENODEV, readback_reason::NONE))?;
    if dst_len < mode.width as u64 * mode.height as u64 * 4 {
        return Err((EINVAL, readback_reason::NONE));
    }
    let mut a = abi::Readback::ZERO;
    a.pixels = dst;
    a.pixels_len = dst_len;
    a.record = record;
    let result = read_back(tgid, &mut a, Observer::Window, None);
    #[cfg(target_arch = "x86_64")]
    if dev::backend() == abi::backend::GK208 {
        crate::gk208::timing::scanout_result(result.is_ok());
    }
    match result {
        Ok(serial) => Ok(serial),
        Err(Refused::Errno(e)) => Err((e, readback_reason::NONE)),
        Err(Refused::Eio(reason, _)) => Err((EIO, reason)),
    }
}

/// Pixel-only screen evidence, authorized by the suite-only root device. Ordinary
/// READBACK and SCANOUT_READBACK still require complete composition provenance.
pub fn observe_screen(request: abi::screen::Request) -> Result<(), i64> {
    // A refusal has its own small output, even when read_back stops before its
    // full record probe. An invalid status destination is still EFAULT.
    probe_writable(request.record, 32)?;
    crate::console::await_repaint();
    let _path = GpuPath::enter();
    let result = if !matches!(with_core(|c| c.admission()), Some(Ok(()))) {
        Err(Refused::Errno(ENODEV))
    } else {
        let mut a = abi::Readback::ZERO;
        a.pixels = request.pixels;
        a.pixels_len = request.len;
        a.record = request.record;
        caller().map_err(Refused::Errno).and_then(|tgid| read_back(tgid, &mut a, Observer::Screen, None))
    };
    let mut failure = match result {
        Ok(_) => return Ok(()),
        Err(Refused::Errno(errno)) => abi::screen::Failure { errno, reason: 0, failed_submission: 0, declared: 0 },
        Err(Refused::Eio(reason, failed_submission)) => abi::screen::Failure { errno: EIO, reason, failed_submission, declared: 0 },
    };
    if failure.errno == EIO && failure.reason == readback_reason::TARGET_INVALID {
        failure.declared = with_core(|c| c.display.binding.and_then(|b| c.resources.get(&b.id))
            .is_some_and(|r| r.invalid && r.invalidated_by == failure.failed_submission
                && r.deliberate_invalidation == failure.failed_submission
                && failure.failed_submission != 0)).unwrap_or(false) as u32;
    }
    let bytes = failure.encode();
    crate::syscall::userptr::write_user_bytes(request.record, bytes.as_ptr(), bytes.len())
        .map_err(|_| EFAULT)?;
    Err(failure.errno)
}

/// Suite checkpoints use this separate request; ARM keeps its latched readback
/// and host-renderer boundary and returns ENODEV for native CRC evidence.
pub fn observe_screen_crc(request: abi::screen::CrcRequest<'_>) -> Result<(), i64> {
    if !crate::test_control::enabled() { return Err(38); }
    probe_writable(request.observation, 32)?;
    let result = (|| -> Result<(), Refused> {
        if dev::backend() != abi::backend::GK208 { return Err(ENODEV.into()); }
        if !screen_proof_enabled() { return Err(38.into()); }
        probe_writable(request.record, abi::screen_crc::MAX_RECORD)?;
        crate::console::await_repaint();
        let _path = GpuPath::enter();
        if !matches!(with_core(|c| c.admission()), Some(Ok(()))) { return Err(ENODEV.into()); }
        let mut a = abi::Readback::ZERO;
        a.pixels = request.pixels;
        a.pixels_len = request.len;
        a.record = request.observation;
        read_back_impl(caller()?, &mut a, Observer::Screen, None, Some(request))
            .map(|_| ())
    })();
    let mut failure = match result {
        Ok(()) => return Ok(()),
        Err(Refused::Errno(errno)) => abi::screen::Failure {errno,reason:0,failed_submission:0,declared:0},
        Err(Refused::Eio(reason,failed_submission)) => abi::screen::Failure {errno:EIO,reason,failed_submission,declared:0},
    };
    if failure.errno == EIO && failure.reason == readback_reason::TARGET_INVALID {
        failure.declared = with_core(|c| c.display.binding.and_then(|b|c.resources.get(&b.id))
            .is_some_and(|r|r.invalid && r.invalidated_by == failure.failed_submission
                && r.deliberate_invalidation == failure.failed_submission && failure.failed_submission != 0))
            .unwrap_or(false) as u32;
    }
    let bytes = failure.encode();
    crate::syscall::userptr::write_user_bytes(request.observation,bytes.as_ptr(),bytes.len()).map_err(|_|EFAULT)?;
    Err(failure.errno)
}

fn screen_proof_enabled() -> bool {
    if crate::drivers::fw_cfg::read_string("opt/breenix/screen-proof").is_some_and(|s|s.trim()=="on") { return true; }
    crate::fs::vfs::read_config("/etc/breenix/screen-proof", 16)
        .is_ok_and(|b| b.as_slice() == b"on\n" || b.as_slice() == b"on")
}

static DISPLAY_CRC_SUMMARY: spin::Mutex<Option<alloc::string::String>> = spin::Mutex::new(None);

#[cfg(target_arch = "x86_64")]
struct SecondaryCrc(Option<u32>);

#[cfg(target_arch = "x86_64")]
impl core::fmt::Display for SecondaryCrc {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if let Some(value) = self.0 { core::fmt::Display::fmt(&text::Hex(&value.to_be_bytes()), f) }
        else { f.write_str("none") }
    }
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn record_display_crc_failure(detail: alloc::string::String) {
    *DISPLAY_CRC_SUMMARY.lock() = Some(detail);
}

/// A human-readable summary of the last completed checkpoint.
pub fn display_crc_summary() -> Result<alloc::string::String, i64> {
    if !crate::test_control::enabled() { return Err(38); }
    if dev::backend() != abi::backend::GK208 { return Err(ENODEV); }
    let snapshot = DISPLAY_CRC_SUMMARY.lock();
    let snapshot = snapshot.as_deref().ok_or(61)?;
    let mut copy = alloc::string::String::new();
    copy.try_reserve_exact(snapshot.len()).map_err(|_| ENOMEM)?;
    copy.push_str(snapshot);
    Ok(copy)
}

/// Who observes target 0, the scanout.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Observer {
    /// READBACK: the current display owner, of a rectangle it names.
    Owner,
    /// SCANOUT_READBACK: an observer the window layer authorized, of the whole bound
    /// target. It neither owns the display nor names the target, and an EIO leaves its
    /// record untouched.
    Window,
    /// Visible mode pixels, without the bounded window-provenance record.
    Screen,
}

const OBSERVATION_TIMEOUT_NS: u64 = 5_000_000_000;

impl Observer {
    fn records_composition(self) -> bool { self != Self::Screen }
    fn deadline(self, now: u64) -> Option<u64> {
        (self == Self::Screen).then(|| now.saturating_add(OBSERVATION_TIMEOUT_NS))
    }
    fn excludes_binding(self, known: bool, bound: bool) -> bool {
        self == Self::Screen && known && !bound
    }
}

/// Why an observation was refused: an errno, or EIO with its reason and, for reason 4,
/// the invalidating submission.
enum Refused {
    Errno(i64),
    Eio(u32, u64),
}

impl From<i64> for Refused {
    fn from(e: i64) -> Self {
        Refused::Errno(e)
    }
}

/// Observe `a`'s rectangle of `a.target` (0, the scanout) for `tgid`, write the pixels and
/// the record, and return the observation serial. `arg`, when given, is READBACK's argument,
/// checked writable before any device work.
fn read_back(tgid: u64, a: &mut abi::Readback, observer: Observer, arg: Option<u64>) -> Result<u64, Refused> {
    read_back_impl(tgid, a, observer, arg, None)
}

fn read_back_impl(tgid: u64, a: &mut abi::Readback, observer: Observer, arg: Option<u64>,
    crc: Option<abi::screen::CrcRequest<'_>>) -> Result<u64, Refused> {
    #[cfg(target_arch = "x86_64")]
    let trace = (dev::backend() == abi::backend::GK208)
        .then(|| crate::gk208::timing::Readback::begin(tgid)).flatten();
    #[cfg(target_arch = "x86_64")]
    let cost_prepare = crate::gk208::cost::phase(crate::gk208::cost::Slot::ReadPrepare);
    let window = observer != Observer::Owner;
    let deadline = observer.deadline(now_ns());
    // Count owner observation with presentation so a VT release cannot expose the
    // next foreground terminal while readback holds the current binding.
    let _presentation = if a.target == 0 && !window {
        if !display::owner(tgid) {
            return Err(Refused::Errno(abi::errno::EPERM));
        }
        Some(crate::console::vt::Presentation::begin(true).ok_or(abi::errno::EPERM)?)
    } else {
        None
    };
    let _scanout = if a.target == 0 {
        if !window && !display::owner(tgid) {
            return Err(Refused::Errno(abi::errno::EPERM));
        }
        #[cfg(target_arch = "x86_64")]
        if window && with_core(|c| c.display.stack.is_empty()).unwrap_or(false) {
            screen::await_binding()?;
        }
        wait_for_traced(deadline, true, |c| {
            (!console::restoring(c.display.owner_sequence)).then_some(c.display.known)
        }, #[cfg(target_arch = "x86_64")] trace.as_ref().map(|t| (t, 3)),
            #[cfg(target_arch = "x86_64")] false, #[cfg(target_arch = "x86_64")] None)
        .map_err(|stop| match stop { Stop::Timeout => ETIMEDOUT, Stop::Interrupted => EINTR })?;
        Some(if window {
            let transition = if crc.is_some() {
                display::Transition::for_crc(deadline)
            } else {
                display::Transition::for_window_observer(deadline)
            };
            transition.map_err(|errno| {
                if observer == Observer::Window && errno == ETIMEDOUT {
                    Refused::Eio(readback_reason::BINDING_UNKNOWN, 0)
                } else { Refused::Errno(errno) }
            })?
        } else {
            display::Transition::for_observation(tgid)?
        })
    } else {
        None
    };
    // display_reset explicitly confirms an empty scanout. An unknown binding
    // instead continues to the existing refusal below, after presentation settles.
    if a.target == 0 && with_core(|c| observer.excludes_binding(c.display.known, c.display.binding.is_some()))
        .unwrap_or(false) {
        return Err(Refused::Errno(abi::screen::NO_CASE));
    }
    if a.target == 0
        && !with_core(|c| c.display.known && c.display.binding.is_some()).unwrap_or(false)
    {
        return Err(Refused::Eio(readback_reason::BINDING_UNKNOWN, 0));
    }
    let (id, fmt, tw, th, pitch, backing) = {
        #[cfg(target_arch = "x86_64")]
        let native_scanout = if observer == Observer::Window && a.target == 0 && dev::backend() == abi::backend::GK208 {
            Some(crate::gk208::observed_scanout()
                .map_err(|_| Refused::Eio(readback_reason::BINDING_UNKNOWN, 0))?)
        } else { None };
        #[cfg(not(target_arch = "x86_64"))]
        let native_scanout: Option<u32> = None;
        with_core(|c| {
            let id = if a.target == 0 {
                if !window && !display::owner(tgid) {
                    return Err(abi::errno::EPERM);
                }
                let accepted = c.display.binding.ok_or(EIO)?.id;
                // The native window observer names the surface resolved from the
                // head's armed state. A stale software binding is no observation.
                let observed = native_scanout.unwrap_or(accepted);
                if observed != accepted { return Err(EIO); }
                observed
            } else {
                c.res_of(tgid, a.target).ok_or(EINVAL)?
            };
            let r = c.resources.get(&id).ok_or(EINVAL)?;
            if !matches!(r.kind, kind::TARGET | kind::TEXTURE) {
                return Err(EINVAL);
            }
            Ok((id, r.format, r.width, r.height, r.pitch, r.backing.clone()))
        })
        .ok_or(ENODEV)?.map_err(|e| {
            if e == EIO && native_scanout.is_some() {
                Refused::Eio(readback_reason::BINDING_UNKNOWN, 0)
            } else { Refused::Errno(e) }
        })?
    };
    // Privileged window observation can read the foreground console. Protect its
    // backing throughout the poison/transfer observation.
    let canvas = core::cell::Cell::new(screen::is_target(id).then(crate::console::hold_canvas));
    if observer == Observer::Screen {
        // Scan origin is (0,0): VirGL SET_SCANOUT (virgl/mod.rs set_scanout),
        // SVGA screen binding (svga/mod.rs set_scanout), GK208 viewport-in
        // (gk208/modeset.rs Viewport::methods).
        // Keep this inside the binding transition that excludes mode changes.
        let mode = with_core(|c| c.display.modes[c.display.mode as usize]).ok_or(ENODEV)?;
        let [x, y, w, h] = abi::screen::rectangle([mode.width, mode.height], [tw, th], Some([0, 0]))
            .ok_or(EIO)?;
        a.x = x;
        a.y = y;
        a.width = w;
        a.height = h;
        a.stride = w * format::bytes(fmt);
    } else if window {
        // The whole bound target, in canonical rows.
        a.x = 0;
        a.y = 0;
        a.width = tw;
        a.height = th;
        a.stride = tw * format::bytes(fmt);
    }
    let (x, y, w, h) = (a.x as u64, a.y as u64, a.width as u64, a.height as u64);
    if w == 0 || h == 0 || x + w > tw as u64 || y + h > th as u64 {
        return Err(Refused::Errno(EINVAL));
    }
    // Canonical BGRA, or one byte per pixel of an R8 texture (record `canonical` 1).
    let row = w * format::bytes(fmt) as u64;
    if (a.stride as u64) < row || a.pixels_len < (h - 1) * a.stride as u64 + row {
        return Err(Refused::Errno(EINVAL));
    }
    // The argument, record and pixel-row pages are checked for mapping and writability
    // before any device work, serial or count (gpu-abi.md, READBACK's EFAULT).
    if let Some(arg) = arg {
        probe_writable(arg, core::mem::size_of::<abi::Readback>())?;
    }
    probe_writable(a.record, record::SIZE)?;
    // The rows' span is a user range, so the row arithmetic below cannot overflow; only the
    // rows' own pages are probed, excluding the gaps a wider stride leaves between them.
    if !crate::memory::layout::is_valid_user_range(
        a.pixels,
        ((h - 1) * a.stride as u64 + row) as usize,
    ) {
        return Err(Refused::Errno(EFAULT));
    }
    let mut probed = u64::MAX;
    for ry in 0..h {
        let start = a.pixels + ry * a.stride as u64;
        let first = start / PAGE as u64;
        let from = if first == probed {
            (first + 1) * PAGE as u64
        } else {
            start
        };
        if from < start + row {
            probe_writable(from, (start + row - from) as usize)?;
        }
        probed = (start + row - 1) / PAGE as u64;
    }
    let refuse = |reason: u32, failed: u64| -> Result<u64, Refused> { Err(Refused::Eio(reason, failed)) };
    match with_core(|c| display::readable(c, tgid, id, window)).ok_or(ENODEV)? {
        Ok(()) => {}
        Err(EIO) => return refuse(readback_reason::BINDING_UNKNOWN, 0),
        Err(e) => return Err(Refused::Errno(e)),
    }
    let staging = Staging::new(tgid, (row * h) as usize)?;
    #[cfg(target_arch = "x86_64")]
    drop(cost_prepare);
    // Wait for the target's accepted writes to complete, then take it for reading.
    // The handle is looked up each time: one destroyed meanwhile is target-dropped.
    let taken = wait_for_traced(deadline, true, |c| {
        if a.target == 0 {
            if (!window && !display::owner(tgid))
                || !c.display.known
                || c.display.binding.is_none_or(|b| b.id != id)
            {
                return Some(Err(readback_reason::BINDING_UNKNOWN));
            }
        } else if c.res_of(tgid, a.target) != Some(id) {
            return Some(Err(readback_reason::TARGET_DROPPED));
        }
        let r = c.resources.get_mut(&id)?;
        if r.lost {
            return Some(Err(readback_reason::TARGET_LOST));
        }
        if r.dropped && a.target != 0 {
            return Some(Err(readback_reason::TARGET_DROPPED));
        }
        if r.writers > 0 || r.reading {
            return None;
        }
        r.reading = true;
        r.cpu_reading = true;
        let composition = r.composition.clone().filter(|p| observer.records_composition() && p.generation == r.generation);
        Some(Ok((r.invalid, r.invalidated_by, r.generation, r.last, composition)))
    }, #[cfg(target_arch = "x86_64")] trace.as_ref().map(|t| (t, 1)),
        #[cfg(target_arch = "x86_64")] true, #[cfg(target_arch = "x86_64")] None);
    let (invalid, invalidated_by, generation, last, composition) = match taken {
        Ok(Ok(t)) => t,
        Ok(Err(reason)) => return refuse(reason, 0),
        Err(Stop::Timeout) => return Err(Refused::Errno(ETIMEDOUT)),
        Err(Stop::Interrupted) => return Err(Refused::Errno(EINTR)),
    };
    // The target is ours to poison and read until its transfers have ended; a transfer
    // whose waiter left keeps the mark until the device returns it, and with it the
    // console's hold, since the device may still write the backing the console draws in.
    let release = || {
        with_core(|c| {
            if let Some(r) = c.resources.get_mut(&id) { r.cpu_reading = false; }
            if let Some(hold) = canvas.take() {
                if c.syncs.values().any(|s| s.reading.contains(&id)) {
                    c.canvas.push((id, hold));
                }
            }
            c.end_reading(id);
        });
        notify();
    };
    if invalid {
        release();
        return refuse(readback_reason::TARGET_INVALID, invalidated_by);
    }
    // Record v2 holds 16 window entries: a composite of more has no partial record.
    if composition.as_ref().is_some_and(|p| p.windows.len() > 16) {
        release();
        return refuse(readback_reason::COMPOSITE_OVERFLOW, 0);
    }
    let observation = match observe(tgid, id, last, &backing, pitch, fmt, *a, &staging.pages, None,
        #[cfg(target_arch = "x86_64")] trace.as_ref()) {
        Ok(o) => o,
        Err((errno, reason)) => {
            release();
            return if errno == EIO {
                refuse(reason, 0)
            } else {
                Err(Refused::Errno(errno))
            };
        }
    };
    let (unwritten, transfer_fence, transfer_answer) =
        (observation.unwritten, observation.fence, observation.answer);
    let readback_surface = (observation.surface, observation.mob);
    let mut rec = [0u8; record::SIZE];
    let put32 = |rec: &mut [u8; record::SIZE], at: usize, v: u32| {
        rec[at..at + 4].copy_from_slice(&v.to_le_bytes())
    };
    let put64 = |rec: &mut [u8; record::SIZE], at: usize, v: u64| {
        rec[at..at + 8].copy_from_slice(&v.to_le_bytes())
    };
    let made = with_core(|c| {
        // The binding is read with the serial: a PRESENT sent during the observation
        // leaves the scanout unknown, and the observation is refused naming that.
        let binding = display::binding(c, tgid, id, window)?;
        let s = c.next_obs;
        c.next_obs += 1;
        #[cfg(target_arch = "x86_64")]
        let native = (dev::backend() == abi::backend::GK208)
            .then(|| crate::gk208::transfer_identities(id)).flatten();
        #[cfg(not(target_arch = "x86_64"))]
        let native: Option<(u32,u32)> = None;
        let (context,resource) = match native {
            Some(identities) => identities,
            None => (last.map_or(Some(0), |l| l.device_ctx).ok_or(EIO)?, dev::resource_id(id).ok_or(EIO)?),
        };
        Ok((s, c.caps.renderer, binding, resource, context))
    })
    .ok_or(ENODEV)?;
    let (serial, renderer, binding, device_resource, device_context) = match made {
        Ok(m) => m,
        Err(e) => {
            release();
            return if e == EIO {
                refuse(readback_reason::BINDING_UNKNOWN, 0)
            } else {
                Err(Refused::Errno(e))
            };
        }
    };
    put32(&mut rec, record::VERSION_OFF, record::VERSION);
    put32(&mut rec, record::SIZE_OFF, record::SIZE as u32);
    put64(&mut rec, record::SERIAL, serial);
    put32(&mut rec, record::BACKEND, dev::backend());
    put32(&mut rec, record::BOUNDARY, record::BOUNDARY_HOST);
    if let Some(b) = binding {
        put32(&mut rec, record::FLAGS, 1);
        put64(&mut rec, record::PRESENT_FENCE, b.fence);
        put32(&mut rec, record::PRESENT_STATUS, b.answer);
    }
    // A window composition's provenance, for the generation observed (414 op 19).
    if let Some(p) = &composition {
        put32(&mut rec, record::FLAGS, u32::from(binding.is_some()) | 2);
        put64(&mut rec, record::COMPOSITE_SERIAL, p.serial);
        put32(&mut rec, record::WINDOW_COUNT, p.windows.len() as u32);
        for (i, w) in p.windows.iter().enumerate() {
            for (k, v) in w.iter().enumerate() {
                put64(&mut rec, record::WINDOWS + 32 * i + 8 * k, *v);
            }
        }
    }
    put32(&mut rec, record::FORMAT, fmt);
    if fmt == format::R8 {
        put32(&mut rec, record::CANONICAL, record::CANONICAL_R8);
    }
    put32(&mut rec, record::X, a.x);
    put32(&mut rec, record::Y, a.y);
    put32(&mut rec, record::WIDTH, a.width);
    put32(&mut rec, record::HEIGHT, a.height);
    put32(&mut rec, record::TARGET_WIDTH, tw);
    put32(&mut rec, record::TARGET_HEIGHT, th);
    put32(&mut rec, record::STRIDE, a.stride);
    put64(&mut rec, record::TARGET, a.target);
    put64(&mut rec, record::RESOURCE, device_resource as u64);
    put64(&mut rec, record::GENERATION, generation);
    if let Some(l) = last {
        put64(&mut rec, record::CONTEXT, device_context as u64);
        put64(&mut rec, record::RENDER_SERIAL, l.serial);
        put64(&mut rec, record::RENDER_FENCE, l.fence);
        put32(&mut rec, record::RENDER_STATUS, l.answer);
        put32(&mut rec, record::RENDER_KIND, l.kind);
    }
    put64(&mut rec, record::READBACK_FENCE, transfer_fence);
    put32(&mut rec, record::READBACK_STATUS, transfer_answer);
    if dev::backend() == abi::backend::GK208 {
        observation::write_backend_fields(&mut rec, observation::BackendFields {
            context:u64::from(device_context),resource:u64::from(device_resource),
            writer:last.map(|l| (l.fence,l.kind,l.answer)),
            transfer_fence,answer:transfer_answer,
        });
        // Both GPU and window observations carry the completed CE copy into
        // staging (gpu.md section 1.8 and BreenGL section 20.2, W4a).
        put32(&mut rec, record::COPY_KIND, abi::gk208::TRANSFER_RELEASE);
        put32(&mut rec, record::COPY_STATUS, transfer_answer);
    } else if dev::is_svga() {
        // The host copy into the readback surface answered as the readback did: both run
        // in the same command buffer, whose status is the answer.
        put32(&mut rec, record::READBACK_KIND, svga::wire::cmd::READBACK_SURFACE);
        put64(&mut rec, record::READBACK_SURFACE, readback_surface.0);
        put64(&mut rec, record::READBACK_MOB, readback_surface.1);
        put32(&mut rec, record::COPY_KIND, svga::wire::cmd::SURFACE_COPY);
        put32(&mut rec, record::COPY_STATUS, transfer_answer);
    } else {
        put32(&mut rec, record::READBACK_KIND, wire::cmd::TRANSFER_FROM_HOST_3D);
    }
    put32(&mut rec, record::POISON, POISON);
    put32(&mut rec, record::UNWRITTEN, unwritten);
    rec[record::RENDERER..record::RENDERER + 64].copy_from_slice(&renderer);
    // Publish pixels after the complete rectangle passed both observations.
    let output = (|| {
        #[cfg(target_arch = "x86_64")]
        let _copy = trace.as_ref().map(|t| t.phase(true));
        #[cfg(target_arch = "x86_64")]
        let _cost = crate::gk208::cost::phase(crate::gk208::cost::Slot::CopyOut);
        // Both the display transition and resource reading mark remain held.
        // No submission can change the pixels between this readback and CRC.
        if let Some(request) = crc {
            if unwritten != 0 { return Err(EIO); }
            #[cfg(target_arch = "x86_64")]
            {
                let present = binding.ok_or(EIO)?;
                *DISPLAY_CRC_SUMMARY.lock() = None;
                let captured = crate::gk208::display_crc::observe(
                    crate::gk208::display_crc::Checkpoint {suite:request.suite,case:request.case,checkpoint:request.checkpoint},
                    abi::screen_crc::Binding {resource:u64::from(device_resource),present_fence:present.fence},
                    [a.width,a.height]).map_err(|error| {
                        let mut detail = DISPLAY_CRC_SUMMARY.lock();
                        if detail.is_none() {
                            let mut summary = alloc::string::String::new();
                            if summary.try_reserve_exact("error=".len() + error.len()).is_ok() {
                                summary.push_str("error=");
                                summary.extend(error.chars().map(|c| if c == ' ' { '_' } else { c }));
                                *detail = Some(summary);
                            }
                        }
                        EIO
                    })?;
                if !captured.eligible() { return Err(EIO); }
                let bytes = captured.encode().map_err(|_| EIO)?;
                crate::syscall::userptr::write_user_bytes(request.record, bytes.as_ptr(), bytes.len()).map_err(|_| EFAULT)?;
                let sample = captured.samples[1];
                let c = &captured.output_config;
                let crc2 = if captured.secondary_absent { None } else { Some(sample.crc2) };
                *DISPLAY_CRC_SUMMARY.lock() = text::render(format_args!(
                    "backend=6 head={} out=sor{} raster={}x{} resource={} present_fence={} crc={:08x} crc2={} entries={} status={}\n",
                    c.rg,c.sor,c.raster[0],c.raster[1],device_resource,present.fence,
                    sample.crc, SecondaryCrc(crc2),captured.samples.len(),captured.status)).ok();
            }
            #[cfg(not(target_arch = "x86_64"))]
            { let _ = request; return Err(ENODEV); }
        }
        if unwritten == 0 {
            let row = row as usize;
            for ry in 0..h as usize {
                let dst = a.pixels + ry as u64 * a.stride as u64;
                staging.pages.try_spans(ry * row, row, |done, ptr, n| {
                    crate::syscall::userptr::write_user_bytes(dst + done as u64, ptr, n)
                        .map_err(|_| EFAULT)
                })?;
            }
        }
        // READBACK's record carries the unwritten count; a window observation's EIO
        // writes only its reason.
        if unwritten != 0 && window {
            return Ok(());
        }
        crate::syscall::userptr::write_user_bytes(a.record, rec.as_ptr(), record::SIZE)
            .map_err(|_| EFAULT)
    })();
    #[cfg(target_arch = "x86_64")]
    if output.is_ok() && unwritten == 0 && observer == Observer::Window && dev::backend() == abi::backend::GK208 {
        // Sample the bytes actually published while the display transition is pinned.
        let resource = u64::from_le_bytes(rec[record::RESOURCE..record::RESOURCE + 8].try_into().unwrap());
        crate::gk208::timing::scanout_published(resource);
    }
    release();
    output?;
    if unwritten != 0 {
        return refuse(readback_reason::UNWRITTEN, 0);
    }
    with_core(|c| {
        if let Some(l) = last {
            if let Some(ctx) = c.contexts.get_mut(&l.ctx) {
                ctx.totals.readbacks += 1;
            }
        }
        if let Some(p) = c.procs.get_mut(&tgid) { p.totals.readbacks += 1; }
    });
    Ok(serial)
}

/// Fail with EFAULT unless the pages of `[addr, addr + len)` are mapped and writable by
/// the caller. Each page is tested with an atomic compare-and-exchange of one of its words
/// with the value it holds, through the recoverable user-access routine: a read-only or
/// unmapped page faults, a copy-on-write page is copied, and no byte the caller's other
/// threads store meanwhile is lost, because the exchange only stores the value it read and
/// retries when the word changed.
fn probe_writable(addr: u64, len: usize) -> Result<(), i64> {
    if len == 0 || !crate::memory::layout::is_valid_user_range(addr, len) {
        return Err(EFAULT);
    }
    let end = addr.checked_add(len as u64).ok_or(EFAULT)?;
    let mut at = addr;
    while at < end {
        if crate::syscall::check_signals_for_wait().is_some() {
            return Err(EINTR);
        }
        let word = at & !3;
        let mut seen = crate::syscall::userptr::read_user_u32(word).map_err(|_| EFAULT)?;
        loop {
            match crate::syscall::userptr::cmpxchg_user_u32(word, seen, seen) {
                Ok(v) if v == seen => break,
                Ok(v) => seen = v,
                Err(_) => return Err(EFAULT),
            }
        }
        at = (at | (PAGE as u64 - 1)).saturating_add(1);
    }
    Ok(())
}

/// Bytes moved through the stack at a time between staging, device backing and the caller.
const STAGING_CHUNK: usize = 512;



struct Observation {
    unwritten: u32,
    fence: u64,
    answer: u32,
    /// SVGA3D DX: the first pass's dedicated readback surface and its MOB.
    surface: u64,
    mob: u64,
}

/// Frames a device writes for one call, such as a readback surface's MOB: charged like
/// staging before they are allocated, and kept, with their charge, by each request that
/// may still write them.
fn device_frames(tgid: u64, bytes: usize) -> Result<Arc<Pages>, i64> {
    let frames = bytes.div_ceil(PAGE);
    let charge = Charge::new(tgid, (frames * PAGE) as u64, false)?;
    let mut pages = Pages::new(frames).ok_or(ENOMEM)?;
    pages.charge_copy(charge);
    Arc::try_new(pages).map_err(|_| ENOMEM)
}

/// Test point 21's resource: another live target of the process, idle, with the same row
/// pitch, that contains the transfer's box, so the box sent to the device stays
/// within the resource it names (section 1.4.1). It is marked as read for the transfer, so
/// no writer or other readback uses its backing meanwhile, and the request holds the
/// backing the device writes. No matching target leaves the point armed.
fn wrong_resource(tgid: u64, id: u32, pitch: u32, x: u32, y: u32, w: u32, h: u32, target: u64) -> Option<(u32, Arc<Pages>)> {
    with_core(|c| {
        let (&rid, _) = c.resources.iter().find(|(rid, r)| {
            **rid != id && r.owner == tgid && r.kind == kind::TARGET && !r.dropped && !r.lost
                && !r.reading && r.writers == 0 && r.pitch == pitch
                && r.width >= x + w && r.height >= y + h
        })?;
        crate::test_control::take(test_point::WRONG_RESOURCE, target)?;
        let r = c.resources.get_mut(&rid)?;
        r.reading = true;
        Some((rid, r.backing.clone()))
    })
    .flatten()
}

/// A transfer of [`observe`] the device has: the request, the fence it carries, its place
/// in band-then-pass order, and test point 21's other resource when it names one.
struct Sent {
    serial: u64,
    fence: u64,
    order: usize,
    other: Option<u32>,
    #[cfg(target_arch = "x86_64")]
    cost: Option<crate::gk208::cost::Guard>,
}

/// A band of [`observe`]'s rectangle: its first row and row count, the pass it is on
/// (0 the poison, 1 its complement) and that pass's transfer, unless test point 22
/// skipped it.
struct Band {
    index: usize,
    by: usize,
    rows: usize,
    pass: usize,
    sent: Option<Sent>,
}

/// Read a rectangle of target `id` into `staging`, band by band: each band is transferred
/// twice, into the poison and into its complement, and the bytes that differ between the
/// two are counted as unwritten (section 1.8). A transfer is a synchronous request
/// under the watchdog that holds the resource it names and the backing the device writes,
/// until the device returns it. SVGA copies into each band's dedicated readback surface;
/// VirGL transfers into the target backing. Two bands are observed at once, so the CPU fills, reads and
/// compares one band while the device transfers the other; within a band the two passes stay
/// in order. Bands begin on row boundaries and `op_resource_create` rounds a pitch up to a
/// multiple of 256 bytes, so two bands share no cache line. Returns the unwritten count and the fence and answer of the
/// first transfer in band-then-pass order. The reason of an EIO comes only from what the
/// kernel observes.
#[allow(clippy::too_many_arguments)]
fn observe(
    tgid: u64,
    id: u32,
    last: Option<LastWrite>,
    backing: &Arc<Pages>,
    pitch: u32,
    fmt: u32,
    a: abi::Readback,
    staging: &Pages,
    preferred_ctx: Option<u32>,
    #[cfg(target_arch = "x86_64")] trace: Option<&crate::gk208::timing::Readback>,
) -> Result<Observation, (i64, u32)> {
    let ctx = with_core(|c| {
        // The scanout's writer may belong to any process, but not to a context being destroyed.
        let live = |cid: &u32| {
            c.contexts.get(cid).is_some_and(|x| {
                (if a.target == 0 { !x.dropped } else { x.owner == tgid })
                    && x.state == CtxState::Live
                    && x.device_alive
            })
        };
        if let Some(ctx) = preferred_ctx { return (live(&ctx).then_some(ctx), false); }
        let found = last.map(|l| l.ctx).filter(live).or_else(|| {
            if a.target == 0 {
                None
            } else {
                c.procs
                    .get(&tgid)
                    .and_then(|p| p.contexts.values().copied().find(live))
            }
        });
        // A target of this epoch outlives the contexts that wrote it while the binding
        // retains it; one from before a reset is lost.
        let current = !c.resetting && c.resources.get(&id).is_some_and(|r| !r.lost && r.epoch == c.epoch);
        (found, current)
    })
    .ok_or((ENODEV, readback_reason::NONE))?;
    let ctx = match ctx {
        (Some(ctx), _) => ctx,
        // The scanout's binding retains the target after the context that last wrote it
        // ended, and it stays observable (gpu-abi.md, op 22): the transfer runs in the
        // kernel screen's context.
        (None, true) if a.target == 0 => screen::observation_context(id).map_err(|e| {
            (e, if e == EIO { readback_reason::DEVICE_ERROR } else { readback_reason::NONE })
        })?,
        (None, _) if a.target == 0 => return Err((EIO, readback_reason::TARGET_LOST)),
        (None, _) => return Err((EINVAL, readback_reason::NONE)),
    };
    let px = format::bytes(fmt) as usize;
    let row = a.width as usize * px;
    let height = a.height as usize;
    let svga = dev::is_svga();
    let stride = if svga { row } else { pitch as usize };
    // Native full-mode observations fit in one band per poison, without more
    // storage: both passes still use the resource's existing pinned backing.
    let band_bytes = if dev::backend() == abi::backend::GK208 { 16 << 20 } else { READBACK_BAND };
    let band_rows = (band_bytes / stride).max(1).min(height);
    // Each in-flight SVGA band has its own GPU-copy readback backing.
    let readbacks = if svga {
        Some([
            device_frames(tgid, band_rows * row).map_err(|e| (e, readback_reason::NONE))?,
            device_frames(tgid, band_rows * row).map_err(|e| (e, readback_reason::NONE))?,
        ])
    } else {
        None
    };
    let memory = |b: &Band| -> &Pages {
        match readbacks.as_ref() {
            Some(pages) => &pages[b.index % 2],
            None => backing,
        }
    };
    let surface = core::cell::Cell::new((0u64, 0u64));
    let bands = height.div_ceil(band_rows);
    let offset = |b: &Band| if svga { 0 } else { (a.y as usize + b.by) * pitch as usize + a.x as usize * px };
    // Poison band `b` with its pass's pattern and send its transfer, unless test point 22
    // skips it.
    let start = |b: &mut Band| -> Result<(), (i64, u32)> {
        #[cfg(target_arch = "x86_64")]
        let cost_poison = crate::gk208::cost::phase(crate::gk208::cost::Slot::Poison);
        let pattern = if b.pass == 0 { POISON } else { !POISON };
        let at = offset(b);
        for r in 0..b.rows {
            memory(b).fill(at + r * stride, row, pattern);
        }
        memory(b).maintain(at, (b.rows - 1) * stride + row, false);
        #[cfg(target_arch = "x86_64")]
        drop(cost_poison);
        b.sent = None;
        let skip = crate::test_control::take(test_point::SKIP_TRANSFER, a.target).is_some();
        if skip && dev::backend() != abi::backend::GK208 { return Ok(()); }
        let ty = (a.y as usize + b.by) as u32;
        let other = wrong_resource(tgid, id, pitch, a.x, ty, a.width, b.rows as u32, a.target);
        let other_id = other.as_ref().map(|(rid, _)| *rid);
        let (named, written) = other.unwrap_or((id, backing.clone()));
        let (serial, fence) = with_core(|c| (c.serial(), c.device_fence()))
            .ok_or((ENODEV, readback_reason::NONE))?;
        let req = match readbacks.as_ref() {
            Some(pages) => {
                let made = svga::readback(
                    Tag::Sync(serial), ctx, fence, id, (named != id).then_some(named),
                    fmt, a.x, ty, a.width, b.rows as u32, pages[b.index % 2].clone(),
                );
                let Some((req, sid, mob)) = made else {
                    release_other(other_id);
                    return Err((EIO, readback_reason::DEVICE_ERROR));
                };
                if surface.get().0 == 0 {
                    surface.set((sid as u64, mob as u64));
                }
                dev::Request::Svga(req)
            }
            None => match dev::transfer_from_host(
                Tag::Sync(serial), ctx, fence, named, written, a.x, ty,
                a.width, b.rows as u32, at as u64, pitch,
            ) {
                Some(request) => request,
                None => {
                    release_other(other_id);
                    return Err((EIO,readback_reason::DEVICE_ERROR));
                }
            },
        };
        #[cfg(target_arch = "x86_64")]
        let req = {
            let mut req = req;
            if let Request::Gk208(request) = &mut req {
                let stale_fence = crate::test_control::take(test_point::STALE_FENCE, a.target).is_some();
                request.transfer_controls(crate::gk208::copy::Extras { skip, stale_fence });
            }
            req
        };
        // The target, and the other resource when the transfer names one.
        let both = [id, named];
        let marks = if named == id { &both[..1] } else { &both[..] };
        #[cfg(target_arch = "x86_64")]
        let cost = crate::gk208::cost::phase(crate::gk208::cost::Slot::Ce);
        let sent = send_sync(serial, req, ctx, marks, marks);
        if sent.is_err() {
            release_other(other_id);
        }
        sent.map_err(device_reason)?;
        b.sent = Some(Sent { serial, fence, order: 2 * b.index + b.pass, other: other_id,
            #[cfg(target_arch = "x86_64")]
            cost,
        });
        Ok(())
    };
    let mut first: Option<(usize, u64, u32)> = None;
    // Take band `b`'s transfer back from the device and check its answer.
    let mut finish = |b: &mut Band| -> Result<(), (i64, u32)> {
        let Some(s) = b.sent.take() else { return Ok(()) };
        let done = await_sync_traced(s.serial, #[cfg(target_arch = "x86_64")] trace,
            #[cfg(target_arch = "x86_64")] true);
        #[cfg(target_arch = "x86_64")]
        drop(s.cost);
        release_other(s.other);
        let mut d = done.map_err(device_reason)?;
        // Test point 20, `stale-fence`: the answer is taken as echoing the next fence.
        if dev::backend() != abi::backend::GK208
            && crate::test_control::take(test_point::STALE_FENCE, a.target).is_some() {
            d.echoed = d.echoed.wrapping_add(1);
        }
        if !dev::ok(d.answer) {
            return Err((EIO, readback_reason::DEVICE_ERROR));
        }
        if !d.matches_fence(s.fence) {
            return Err((EIO, readback_reason::FENCE_MISMATCH));
        }
        if first.is_none_or(|(order, _, _)| s.order < order) {
            let recorded = if dev::backend() == abi::backend::GK208 { s.fence } else { d.echoed };
            first = Some((s.order, recorded, d.answer));
        }
        Ok(())
    };
    let mut seen = [0u8; PAGE];
    let mut unwritten = 0u32;
    // The first observation lands straight in the staging; the second is compared with it
    // a frame at a time.
    let mut read = |b: &Band| {
        #[cfg(target_arch = "x86_64")]
        let _copy = trace.map(|t| t.phase(true));
        #[cfg(target_arch = "x86_64")]
        let _cost = crate::gk208::cost::phase(crate::gk208::cost::Slot::Compare);
        let at = offset(b);
        for r in 0..b.rows {
            let src = at + r * stride;
            let _ = staging.try_spans((b.by + r) * row, row, |done, ptr, n| {
                // SAFETY: the span lies inside one of the staging's frames, which only
                // this call uses.
                let kept = unsafe { core::slice::from_raw_parts_mut(ptr, n) };
                if b.pass == 0 {
                    observation::read(memory(b), src + done, kept);
                } else if n > 64 {
                    unwritten += observation::compare(memory(b), src + done, kept);
                } else {
                    // Tiny edge spans can use the same scratch as before.
                    observation::read(memory(b), src + done, &mut seen[..n]);
                    unwritten += observation::differing(&seen[..n], kept);
                }
                Ok::<(), ()>(())
            });
        }
    };
    let mut lanes: [Option<Band>; 2] = [None, None];
    let mut next = 0usize;
    let outcome = (|| -> Result<(), (i64, u32)> {
        // Start the next band, if any, in `lane`.
        let mut open = |lane: &mut Option<Band>| -> Result<(), (i64, u32)> {
            if next < bands {
                let by = next * band_rows;
                let b = lane.insert(Band { index: next, by, rows: band_rows.min(height - by), pass: 0, sent: None });
                next += 1;
                start(b)?;
            }
            Ok(())
        };
        for lane in lanes.iter_mut() {
            open(lane)?;
        }
        loop {
            let mut active = false;
            for lane in lanes.iter_mut() {
                let Some(b) = lane.as_mut() else { continue };
                active = true;
                if crate::syscall::check_signals_for_wait().is_some() {
                    return Err((EINTR, readback_reason::NONE));
                }
                finish(b)?;
                read(b);
                // A ready completion need not sleep. Check again before the
                // complement or next band extends syscall kill custody.
                if crate::syscall::check_signals_for_wait().is_some() {
                    return Err((EINTR, readback_reason::NONE));
                }
                if b.pass == 0 {
                    b.pass = 1;
                    start(b)?;
                    continue;
                }
                if fmt == format::R8G8B8A8 {
                    #[cfg(target_arch = "x86_64")]
                    let _copy = trace.map(|t| t.phase(true));
                    #[cfg(target_arch = "x86_64")]
                    let _cost = crate::gk208::cost::phase(crate::gk208::cost::Slot::Compare);
                    // Canonical bytes are BGRA (record v2's `canonical` 0).
                    let _ = staging.try_spans(b.by * row, b.rows * row, |_, ptr, n| {
                        // SAFETY: canonicalization owns staging after both passes;
                        // four-byte rows and page boundaries preserve pixel alignment.
                        let pixels = unsafe { core::slice::from_raw_parts_mut(ptr, n) };
                        for px in pixels.chunks_exact_mut(4) { px.swap(0, 2); }
                        Ok::<(), ()>(())
                    });
                }
                *lane = None;
                open(lane)?;
            }
            if !active {
                return Ok(());
            }
        }
    })();
    if let Err(e) = outcome {
        // A transfer still with the device keeps its marks and holds until it returns.
        for b in lanes.iter_mut().flatten() {
            if let Some(s) = b.sent.take() {
                with_core(|c| c.abandon(s.serial));
                release_other(s.other);
            }
        }
        return Err(e);
    }
    let (_, fence, answer) = first.unwrap_or((0, 0, 0));
    Ok(Observation {
        unwritten,
        fence,
        answer,
        surface: surface.get().0,
        mob: surface.get().1,
    })
}

/// An EIO's readback reason from a synchronous request's failure status.
fn device_reason((e, status): (i64, u32)) -> (i64, u32) {
    match status {
        fence_status::DEVICE_HUNG => (e, readback_reason::DEVICE_HUNG),
        fence_status::DEVICE_RESET => (e, readback_reason::DEVICE_RESET),
        _ => (e, readback_reason::DEVICE_ERROR),
    }
}

/// Recheck a device reader's exclusion without ending another CPU's active access.
fn release_other(rid: Option<u32>) {
    let Some(rid) = rid else { return };
    with_core(|c| c.end_reading(rid));
    notify();
}

/// End a CPU copy/observation, keeping its exclusion until outstanding DMA ends.
fn release_cpu_read(rid: u32) {
    with_core(|c| {
        if let Some(r) = c.resources.get_mut(&rid) { r.cpu_reading = false; }
        c.end_reading(rid);
    });
    notify();
}

fn op_counters(arg: u64, len: u64) -> Result<u64, i64> {
    let mut a: abi::Counters = read_arg(arg, len)?;
    let mut input = a;
    input.context = 0;
    if input != abi::Counters::ZERO {
        return Err(EINVAL);
    }
    let tgid = caller()?;
    let filled = with_core(|c| {
        let proc_live = c.procs.get(&tgid);
        let fill = |out: &mut abi::Counters, t: &Totals| {
            out.submissions = t.submissions;
            out.draws = t.draws;
            out.instances = t.instances;
            out.fragment_area = t.area;
            out.work_estimate = t.estimate;
            out.readbacks = t.readbacks;
            out.ring_waits = t.ring_waits;
            out.device_errors = t.device_errors;
            out.uploads_image = t.uploads_image;
            out.uploads_fixture = t.uploads_fixture;
        };
        let mut out = abi::Counters::ZERO;
        out.context = a.context;
        if a.context == 0 {
            if let Some(p) = proc_live {
                fill(&mut out, &p.totals);
                out.contexts = p.contexts.len() as u64;
                // Contexts ready after catalogue setup: private clear/copy contexts have no
                // catalogue work; rendering contexts require native completion of each step.
                out.warmed = p.contexts.values()
                    .filter(|id| c.contexts.get(*id).is_some_and(|x| x.state == CtxState::Live && (!x.warm_catalogue || (x.warm & x.warm_required) == x.warm_required)))
                    .count() as u64;
                out.resources = p.resources.len() as u64;
                out.resource_bytes = p.quota.resource_bytes();
                out.copy_bytes = p.quota.copies.load(Ordering::Acquire);
            }
        } else {
            let id = c.ctx_of(tgid, a.context)?;
            let ctx = c.contexts.get(&id)?;
            fill(&mut out, &ctx.totals);
            out.state = match ctx.state {
                CtxState::Quarantined => abi::context_state::QUARANTINED,
                CtxState::Reset => abi::context_state::RESET,
                _ if !ctx.warm_catalogue || (ctx.warm & ctx.warm_required) == ctx.warm_required => abi::context_state::LIVE,
                _ => abi::context_state::WARMING,
            };
            out.warmed = ctx.warmed() as u64;
            if let Some(p) = proc_live {
                out.contexts = p.contexts.len() as u64;
                out.resources = p.resources.len() as u64;
                out.resource_bytes = p.quota.resource_bytes();
                out.copy_bytes = p.quota.copies.load(Ordering::Acquire);
            }
        }
        out.device_contexts = c.contexts.values().filter(|x| x.owner == tgid && x.device_alive).count() as u64;
        Some(out)
    })
    .flatten();
    match filled {
        Some(out) => {
            a = out;
            write_arg(arg, &a)?;
            Ok(0)
        }
        None => Err(EINVAL),
    }
}

/// Each process's completed presents, one `<tgid> <count>` line per process that has
/// presented (`/proc/breenix/stage-composites`): the kernel's record of when the suite's run
/// stage changed the screen, independent of the runner's own timestamps.
pub fn present_records() -> Result<alloc::string::String, i64> {
    use core::fmt::Write;
    #[cfg(target_arch = "x86_64")]
    let owners = arch::with_interrupts(display::present_counts)?;
    #[cfg(not(target_arch = "x86_64"))]
    let owners = display::present_counts()?;
    let mut out = alloc::string::String::new();
    for (tgid, presents) in owners {
        let _ = writeln!(out, "{tgid} {presents}");
    }
    Ok(out)
}

/// Whether the admitted GPU core owns the display path.
pub fn display_active() -> bool {
    display::active()
}

/// Whether the admitted device's boot-owned console allocations have finished.
#[cfg(target_arch = "aarch64")]
pub(crate) fn boot_settled() -> bool {
    with_core(|c| c.status != abi::status::ADMITTED || console::preparation_settled(c.epoch))
        .unwrap_or(true)
}

pub fn take_display(vt: usize) -> SyscallResult {
    let _path = GpuPath::enter();
    #[cfg(target_arch = "x86_64")]
    if crate::gk208::takeover_started() {
        // Takeover may be the first GPU call, before CAPS. Initialize its
        // shared ownership stack before installing the display owner.
        if let Err(e) = arch::with_interrupts(native_caps_startup) { return result(Err(e)); }
        if !display::active() { return result(Err(ENODEV)); }
    }
    let tid = match crate::task::scheduler::current_thread_id() {
        Some(t) => t,
        None => return result(Err(EINVAL)),
    };
    let identity = crate::process::with_process_manager(|m| {
        m.find_process_by_thread(tid).map(|(pid, p)| {
            (
                pid.as_u64(),
                p.thread_group_id.unwrap_or(pid.as_u64()),
                p.cred.euid,
            )
        })
    })
    .flatten();
    let Some((pid, group, uid)) = identity else {
        return result(Err(EINVAL));
    };
    if uid != 0 {
        return result(Err(abi::errno::EPERM));
    }
    #[cfg(target_arch = "x86_64")]
    if with_core(|c| c.display.stack.is_empty()).unwrap_or(false) {
        if let Err(error) = arch::with_interrupts(|| screen::await_binding()) {
            return result(Err(error));
        }
    }
    let outcome = display::take(group, pid, vt);
    if outcome.is_ok() {
        crate::process::with_process_manager(|m| {
            if let Some(p) = m.get_process_mut(crate::process::ProcessId::new(pid)) {
                p.has_display_ownership = true;
            }
        });
        // The screen console stops drawing until the display comes back (`screen::restore`).
        crate::console::take_display();
    }
    result(outcome.map(|()| 0))
}
pub fn give_display() -> SyscallResult {
    let _path = GpuPath::enter();
    let restore = || caller().and_then(display::back).map(|()| 0);
    #[cfg(target_arch = "x86_64")]
    let outcome = arch::with_interrupts(restore);
    #[cfg(target_arch = "aarch64")]
    let outcome = restore();
    result(outcome)
}

/// A graphics terminal returned to the foreground: restore its latest retained GPU frame.
pub fn vt_resumed() {
    with_core(|c| console::request_restore(c.display.owner_sequence));
    notify();
}

/// The admitted display catalogue for the native upload resource envelope.
#[cfg(target_arch = "x86_64")]
pub fn evidence_modes() -> Result<Option<alloc::string::String>, i32> {
    with_core(|c| {
        use core::fmt::Write;
        let mut row = alloc::string::String::new();
        row.try_reserve_exact(64 + c.display.modes.len() * 36).map_err(|_| ENOMEM as i32)?;
        write!(row, "GT710_EVIDENCE_MODES {{\"default\":{},\"modes\":[", display::KERNEL_MODE).map_err(|_| ENOMEM as i32)?;
        for (index, mode) in c.display.modes.iter().enumerate() {
            write!(row, "{}[{},{},{}]", if index == 0 { "" } else { "," }, mode.width, mode.height, mode.scale).map_err(|_| ENOMEM as i32)?;
        }
        row.push_str("]}\n");
        Ok(row)
    }).transpose()
}
