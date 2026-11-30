//! The ARM64 profiling instrument (cargo feature `profile`, ruling DEV-121(3a)).
//!
//! This module and its call sites are compiled only with the feature
//! (`cfg(feature = "profile")` on each), so the production kernel and its
//! timing do not change. With the feature the instrument is idle until
//! userspace starts it (`SYSCALL`), and while idle a hook costs one relaxed load.
//!
//! While started it keeps:
//!
//! - **PC samples.** Each CPU's virtual timer is armed at `SAMPLE_HZ` instead of
//!   the scheduler's 1 kHz (`clamp_interval`). A timer interrupt records the
//!   interrupted PC, EL0 or EL1, tid and pid, and for an EL1 sample the kernel
//!   context the thread was in (a syscall number, a fault, or neither), into this
//!   CPU's ring. The rings are allocated once at boot (`init`); the interrupt only
//!   stores into them, and a full ring counts the sample as dropped. A sample
//!   taken while the CPU runs its idle thread is counted as idle and not stored.
//!   The timer interrupts between two scheduler ticks only sample (`subtick`),
//!   so the scheduler, quantum and lockup bookkeeping keep their 1 ms rhythm.
//!   Code that runs with IRQs masked cannot be sampled; its time lands on the
//!   instruction that unmasks them.
//! - **Accounting** in CNTVCT ticks: per syscall number its count and its time
//!   from entry to exit (blocked time included); page faults by kind with count
//!   and time; time each CPU spent in its idle thread; time in IRQ handlers;
//!   virtio-blk requests, bytes and time waiting on them. Context switches and
//!   IRQs are the deltas of the tracing counters over the window.
//! - **User images.** Which file each EL0 PC belongs to is resolved on the Mac
//!   from two tables: the executable file mappings of each process, snapshotted
//!   when it calls exit, exit_group or execve (`snapshot_current_images`), and the
//!   path of each file opened or exec'd while started (`note_name`).
//!
//! The control syscall (`sys_profile`) starts, stops, resets and dumps it. This
//! is a diagnostic kernel: the syscall checks no credentials, so the rig's
//! unprivileged SSH account can drive it. The dump format is documented on
//! `dump_into` and parsed by `scripts/profile/bprof_report.py`.
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::arch_impl::aarch64::constants::MAX_CPUS;
use crate::arch_impl::aarch64::exception_frame::Aarch64ExceptionFrame;
use crate::syscall::SyscallResult;

/// The control syscall's number (Breenix-specific; unused by Linux's table).
pub const SYSCALL: u64 = 520;
/// The PC sampling rate.
pub const SAMPLE_HZ: u64 = 4000;
/// Non-idle samples each CPU's ring holds: 16 s of one busy CPU at 4 kHz.
pub const RING_SAMPLES: usize = 1 << 16;
/// Syscall numbers counted individually; larger numbers share the last slot.
pub const SYSCALL_SLOTS: usize = 1024;
/// Per-thread words, indexed by tid modulo this.
const TID_SLOTS: usize = 4096;
/// Executable mappings the image table holds.
const IMAGE_CAPACITY: usize = 16384;
/// Paths the name table holds, and the bytes kept of each.
const NAME_CAPACITY: usize = 2048;
const NAME_BYTES: usize = 200;

/// Fault kinds, in dump order.
pub const FAULT_ANON: u32 = 0;
pub const FAULT_FILE_CACHE: u32 = 1;
pub const FAULT_FILE_IO: u32 = 2;
pub const FAULT_COW: u32 = 3;
pub const FAULT_OTHER: u32 = 4;
const FAULT_KINDS: usize = 5;
/// A fault's context until its resolution names the kind; a fault that ends
/// without one is counted as `FAULT_OTHER`.
const FAULT_PENDING: u32 = 5;

/// Block request kinds, in dump order.
pub const BLOCK_READ: usize = 0;
pub const BLOCK_WRITE: usize = 1;
pub const BLOCK_FLUSH: usize = 2;

/// A sample's kernel context (`Sample::ctx`): 0, or one of these tags with a
/// syscall number or a fault kind in the low 16 bits.
const CTX_SYSCALL: u32 = 1 << 16;
const CTX_FAULT: u32 = 2 << 16;
/// An IRQ handler that interrupted EL0 (only in `LAST`).
const CTX_IRQ: u32 = 3 << 16;

/// `Sample::flags`.
const FLAG_EL1: u32 = 1;
const FLAG_KTHREAD: u32 = 2;
/// An EL0 sample at the PC this CPU just returned to, within one sampling
/// interval of the return: the timer fired while the kernel's entry or exit
/// path ran with IRQs masked and was taken at the first user instruction.
/// `ctx` is then the kernel work the thread returned from (`LAST`).
const FLAG_MASKED_RETURN: u32 = 4;

const DUMP_MAGIC: &[u8; 8] = b"BXPROF1\0";
const DUMP_VERSION: u32 = 1;
const CPU_FIELDS: usize = 12;

/// One PC sample: 32 bytes, as dumped.
#[repr(C)]
#[derive(Clone, Copy)]
struct Sample {
    pc: u64,
    ts: u64,
    pid: u32,
    tid: u32,
    ctx: u32,
    flags: u32,
}
const _: () = assert!(core::mem::size_of::<Sample>() == 32);

/// One executable file mapping of a process: 56 bytes, as dumped.
#[repr(C)]
#[derive(Clone, Copy)]
struct Image {
    ts: u64,
    pid: u32,
    prot: u32,
    start: u64,
    end: u64,
    /// File page index of `start`, or `u64::MAX` when it could not be read.
    pgoff: u64,
    mount: u64,
    ino: u64,
}
const _: () = assert!(core::mem::size_of::<Image>() == 56);

/// A file's path, by its mount and inode: 224 bytes, as dumped.
#[repr(C)]
#[derive(Clone, Copy)]
struct Name {
    mount: u64,
    ino: u64,
    len: u32,
    _pad: u32,
    path: [u8; NAME_BYTES],
}
const _: () = assert!(core::mem::size_of::<Name>() == 224);

struct Cpu {
    ring: AtomicPtr<Sample>,
    /// Samples stored; written only by this CPU's timer interrupt.
    len: AtomicUsize,
    dropped: AtomicU64,
    idle_samples: AtomicU64,
    /// Sampler interrupts taken while started.
    ticks: AtomicU64,
    irq_time: AtomicU64,
    idle_time: AtomicU64,
    /// CNTVCT at which this CPU's open idle stretch began, or 0.
    idle_since: AtomicU64,
    /// CNTVCT of this CPU's last full scheduler tick (`subtick`).
    last_full: AtomicU64,
    ctxsw_start: AtomicU64,
    ctxsw: AtomicU64,
    irq_start: AtomicU64,
    irqs: AtomicU64,
    /// The PC and CNTVCT of this CPU's last return to EL0 (`note_return`).
    return_pc: AtomicU64,
    return_at: AtomicU64,
}

impl Cpu {
    const fn new() -> Self {
        Self {
            ring: AtomicPtr::new(core::ptr::null_mut()),
            len: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
            idle_samples: AtomicU64::new(0),
            ticks: AtomicU64::new(0),
            irq_time: AtomicU64::new(0),
            idle_time: AtomicU64::new(0),
            idle_since: AtomicU64::new(0),
            last_full: AtomicU64::new(0),
            ctxsw_start: AtomicU64::new(0),
            ctxsw: AtomicU64::new(0),
            irq_start: AtomicU64::new(0),
            irqs: AtomicU64::new(0),
            return_pc: AtomicU64::new(0),
            return_at: AtomicU64::new(0),
        }
    }
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The sampling interval in counter ticks, set at start.
static INTERVAL: AtomicU64 = AtomicU64::new(0);
static START: AtomicU64 = AtomicU64::new(0);
static STOP: AtomicU64 = AtomicU64::new(0);
static CPUS: [Cpu; MAX_CPUS] = [const { Cpu::new() }; MAX_CPUS];

static SYS_COUNT: [AtomicU64; SYSCALL_SLOTS] = [const { AtomicU64::new(0) }; SYSCALL_SLOTS];
static SYS_DONE: [AtomicU64; SYSCALL_SLOTS] = [const { AtomicU64::new(0) }; SYSCALL_SLOTS];
static SYS_TIME: [AtomicU64; SYSCALL_SLOTS] = [const { AtomicU64::new(0) }; SYSCALL_SLOTS];
static SYS_MAX: [AtomicU64; SYSCALL_SLOTS] = [const { AtomicU64::new(0) }; SYSCALL_SLOTS];

static FAULT_COUNT: [AtomicU64; FAULT_KINDS] = [const { AtomicU64::new(0) }; FAULT_KINDS];
static FAULT_TIME: [AtomicU64; FAULT_KINDS] = [const { AtomicU64::new(0) }; FAULT_KINDS];

static BLOCK_COUNT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static BLOCK_BYTES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static BLOCK_TIME: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Each thread's kernel context, `(tid << 32) | ctx`, by tid modulo `TID_SLOTS`.
/// A slot another tid holds reads as no context.
static CONTEXT: [AtomicU64; TID_SLOTS] = [const { AtomicU64::new(0) }; TID_SLOTS];
/// Block requests each thread issued, by tid modulo `TID_SLOTS`: a fault that
/// waited on one is a file fault needing I/O.
static IO_MARKS: [AtomicU32; TID_SLOTS] = [const { AtomicU32::new(0) }; TID_SLOTS];
/// The kernel work each thread last left, `(tid << 32) | ctx`, by tid modulo
/// `TID_SLOTS`: its last syscall or fault, or an IRQ that interrupted EL0.
static LAST: [AtomicU64; TID_SLOTS] = [const { AtomicU64::new(0) }; TID_SLOTS];

#[inline(always)]
fn note_last(tid: u64, ctx: u32) {
    LAST[(tid as usize) & (TID_SLOTS - 1)].store(context_word(tid, ctx), Ordering::Relaxed);
}

#[inline(always)]
fn last_of(tid: u64) -> u32 {
    let word = LAST[(tid as usize) & (TID_SLOTS - 1)].load(Ordering::Relaxed);
    if word >> 32 == tid & 0xFFFF_FFFF {
        word as u32
    } else {
        0
    }
}

struct Tables {
    images: Vec<Image>,
    images_dropped: u64,
    names: Vec<Name>,
    names_dropped: u64,
}

static TABLES: spin::Mutex<Tables> = spin::Mutex::new(Tables {
    images: Vec::new(),
    images_dropped: 0,
    names: Vec::new(),
    names_dropped: 0,
});

#[inline(always)]
fn now() -> u64 {
    let value: u64;
    // SAFETY: reading the virtual counter has no side effects.
    unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) value, options(nomem, nostack)) };
    value
}

#[inline(always)]
fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn this_cpu() -> usize {
    crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize
}

/// The current thread's tid and owning pid (0 for a kernel thread).
#[inline(always)]
fn current_ids() -> (u64, u64) {
    // SAFETY: the installed thread stays live while it runs on this CPU.
    match unsafe { crate::task::thread::arm_current_thread_ptr().as_ref() } {
        Some(thread) => (thread.id(), thread.owner_pid.unwrap_or(0)),
        None => (0, 0),
    }
}

#[inline(always)]
fn context_slot(tid: u64) -> &'static AtomicU64 {
    &CONTEXT[(tid as usize) & (TID_SLOTS - 1)]
}

#[inline(always)]
fn context_word(tid: u64, ctx: u32) -> u64 {
    (tid << 32) | u64::from(ctx)
}

/// `tid`'s kernel context, or 0 when its slot holds another thread's.
#[inline(always)]
fn context_of(tid: u64) -> u32 {
    let word = context_slot(tid).load(Ordering::Relaxed);
    if word >> 32 == tid & 0xFFFF_FFFF {
        word as u32
    } else {
        0
    }
}

/// Reserve the sample rings and tables, once at boot, after the heap.
pub fn init() {
    for cpu in CPUS.iter() {
        let mut ring: Vec<Sample> = Vec::new();
        if ring.try_reserve_exact(RING_SAMPLES).is_err() {
            crate::serial_println!("[profile] could not reserve a sample ring");
            continue;
        }
        let ring = ring.leak();
        cpu.ring.store(ring.as_mut_ptr(), Ordering::Release);
    }
    let mut tables = TABLES.lock();
    if tables.images.try_reserve_exact(IMAGE_CAPACITY).is_err()
        || tables.names.try_reserve_exact(NAME_CAPACITY).is_err()
    {
        crate::serial_println!("[profile] could not reserve the image tables");
    }
    drop(tables);
    crate::serial_println!(
        "[profile] instrument ready: {} Hz, {} samples per CPU, syscall {}",
        SAMPLE_HZ,
        RING_SAMPLES,
        SYSCALL
    );
}

// ---------------------------------------------------------------- timer

/// The timer interval to arm: at most the sampling interval while started.
/// VMware's dual-timer path keeps its own interval and samples at 1 kHz.
#[inline(always)]
pub fn clamp_interval(ticks: u64) -> u64 {
    if !active() || crate::platform_config::is_vmware() {
        return ticks;
    }
    match INTERVAL.load(Ordering::Relaxed) {
        0 => ticks,
        interval => ticks.min(interval),
    }
}

/// Whether this timer interrupt only samples: started, and less than seven
/// eighths of a scheduler interval since this CPU's last full tick. A full tick
/// records its time.
#[inline(always)]
pub fn subtick(cpu: usize, period: u64) -> bool {
    let Some(state) = CPUS.get(cpu) else {
        return false;
    };
    let now = now();
    let last = state.last_full.load(Ordering::Relaxed);
    if active() && !crate::platform_config::is_vmware() && last != 0
        && now.wrapping_sub(last) < period - period / 8
    {
        return true;
    }
    state.last_full.store(now, Ordering::Relaxed);
    false
}

/// Record the PC sample of one timer interrupt on `cpu`. IRQ context: it uses
/// atomics and one store into the ring reserved at boot; no lock, allocation
/// or output.
#[inline(always)]
pub fn sample(frame: &Aarch64ExceptionFrame, cpu: usize) {
    if !active() {
        return;
    }
    let Some(state) = CPUS.get(cpu) else {
        return;
    };
    state.ticks.fetch_add(1, Ordering::Relaxed);
    if crate::task::scheduler::is_cpu_idle(cpu) {
        state.idle_samples.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let len = state.len.load(Ordering::Relaxed);
    let ring = state.ring.load(Ordering::Relaxed);
    if len >= RING_SAMPLES || ring.is_null() {
        state.dropped.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let el1 = frame.spsr & 0xF != 0;
    let (tid, pid) = current_ids();
    let ts = now();
    let mut flags = if el1 { FLAG_EL1 } else { 0 };
    if pid == 0 {
        flags |= FLAG_KTHREAD;
    }
    let interval = INTERVAL.load(Ordering::Relaxed);
    let mut ctx = if el1 { context_of(tid) } else { 0 };
    if !el1
        && frame.elr == state.return_pc.load(Ordering::Relaxed)
        && ts.wrapping_sub(state.return_at.load(Ordering::Relaxed)) < interval
    {
        flags |= FLAG_MASKED_RETURN;
        ctx = last_of(tid);
    }
    let value = Sample { pc: frame.elr, ts, pid: pid as u32, tid: tid as u32, ctx, flags };
    // SAFETY: `len < RING_SAMPLES`, the ring holds that many, and only this
    // CPU's timer interrupt (IRQs masked) writes this CPU's ring.
    unsafe { ring.add(len).write(value) };
    state.len.store(len + 1, Ordering::Release);
}

// ---------------------------------------------------------------- accounting

/// Credit `cpu`'s idle time when its idle thread starts (`idle`) or stops.
#[inline]
pub fn idle_change(cpu: usize, idle: bool) {
    if !active() {
        return;
    }
    let Some(state) = CPUS.get(cpu) else {
        return;
    };
    let now = now();
    if idle {
        state.idle_since.store(now, Ordering::Relaxed);
    } else {
        let since = state.idle_since.swap(0, Ordering::Relaxed);
        if since != 0 && now > since {
            state.idle_time.fetch_add(now - since, Ordering::Relaxed);
        }
    }
}

/// Record a return to EL0 on this CPU: its PC and time (`FLAG_MASKED_RETURN`).
/// Called on each ERET path's last kernel work, IRQs masked.
#[inline(always)]
pub fn note_return(frame: &Aarch64ExceptionFrame) {
    if !active() || frame.spsr & 0xF != 0 {
        return;
    }
    if let Some(state) = CPUS.get(this_cpu()) {
        state.return_pc.store(frame.elr, Ordering::Relaxed);
        state.return_at.store(now(), Ordering::Relaxed);
    }
}

/// An IRQ handler's time, from entry to the end of `handle_irq`. One that
/// interrupted EL0 becomes its thread's last kernel work when it ends.
pub struct IrqScope {
    start: u64,
    from_el0: bool,
}

impl IrqScope {
    #[inline(always)]
    pub fn enter(frame: *const Aarch64ExceptionFrame) -> Self {
        if !active() {
            return Self { start: 0, from_el0: false };
        }
        // SAFETY: the assembly entry passes the frame it just saved.
        let from_el0 = unsafe { frame.as_ref() }.is_some_and(|frame| frame.spsr & 0xF == 0);
        Self { start: now(), from_el0 }
    }
}

impl Drop for IrqScope {
    #[inline(always)]
    fn drop(&mut self) {
        if self.start == 0 {
            return;
        }
        if let Some(state) = CPUS.get(this_cpu()) {
            state.irq_time.fetch_add(now().wrapping_sub(self.start), Ordering::Relaxed);
        }
        if self.from_el0 {
            note_last(current_ids().0, CTX_IRQ);
        }
    }
}

/// One syscall, from `handle_el0_syscall`'s entry to its result (both dispatch
/// paths): its count at entry, its time when it returns. The thread's context
/// reads as the syscall meanwhile.
pub struct SyscallScope {
    start: u64,
    slot: usize,
    tid: u64,
    previous: u64,
    ctx: u32,
}

impl SyscallScope {
    #[inline(always)]
    pub fn enter(number: u64) -> Self {
        if !active() {
            return Self { start: 0, slot: 0, tid: 0, previous: 0, ctx: 0 };
        }
        let slot = (number as usize).min(SYSCALL_SLOTS - 1);
        SYS_COUNT[slot].fetch_add(1, Ordering::Relaxed);
        let (tid, _) = current_ids();
        let ctx = CTX_SYSCALL | (number.min(0xFFFF) as u32);
        let previous = context_slot(tid).swap(context_word(tid, ctx), Ordering::Relaxed);
        Self { start: now(), slot, tid, previous, ctx }
    }
}

impl Drop for SyscallScope {
    #[inline(always)]
    fn drop(&mut self) {
        if self.start == 0 {
            return;
        }
        let elapsed = now().wrapping_sub(self.start);
        SYS_DONE[self.slot].fetch_add(1, Ordering::Relaxed);
        SYS_TIME[self.slot].fetch_add(elapsed, Ordering::Relaxed);
        SYS_MAX[self.slot].fetch_max(elapsed, Ordering::Relaxed);
        context_slot(self.tid).store(self.previous, Ordering::Relaxed);
        note_last(self.tid, self.ctx);
    }
}

/// One data or instruction abort, from its handler's entry to its return. The
/// resolution names its kind (`fault_kind`); a file fault whose thread issued a
/// block request meanwhile is `FAULT_FILE_IO`.
pub struct FaultScope {
    start: u64,
    tid: u64,
    previous: u64,
    io: u32,
}

impl FaultScope {
    #[inline(always)]
    pub fn enter() -> Self {
        if !active() {
            return Self { start: 0, tid: 0, previous: 0, io: 0 };
        }
        let (tid, _) = current_ids();
        let previous = context_slot(tid).swap(context_word(tid, CTX_FAULT | FAULT_PENDING), Ordering::Relaxed);
        let io = IO_MARKS[(tid as usize) & (TID_SLOTS - 1)].load(Ordering::Relaxed);
        Self { start: now(), tid, previous, io }
    }
}

impl Drop for FaultScope {
    #[inline(always)]
    fn drop(&mut self) {
        if self.start == 0 {
            return;
        }
        let elapsed = now().wrapping_sub(self.start);
        let ctx = context_of(self.tid);
        let mut kind = if ctx & 0xFFFF_0000 == CTX_FAULT { ctx & 0xFFFF } else { FAULT_OTHER };
        let io = IO_MARKS[(self.tid as usize) & (TID_SLOTS - 1)].load(Ordering::Relaxed);
        if kind == FAULT_FILE_CACHE && io != self.io {
            kind = FAULT_FILE_IO;
        }
        let kind = (kind as usize).min(FAULT_KINDS - 1);
        FAULT_COUNT[kind].fetch_add(1, Ordering::Relaxed);
        FAULT_TIME[kind].fetch_add(elapsed, Ordering::Relaxed);
        context_slot(self.tid).store(self.previous, Ordering::Relaxed);
        // A fault inside a syscall returns to it, not to EL0.
        if self.previous as u32 == 0 || self.previous >> 32 != self.tid & 0xFFFF_FFFF {
            note_last(self.tid, CTX_FAULT | kind as u32);
        }
    }
}

/// Name the kind of the fault the current thread is resolving.
#[inline(always)]
pub fn fault_kind(kind: u32) {
    if !active() {
        return;
    }
    let (tid, _) = current_ids();
    let slot = context_slot(tid);
    let word = slot.load(Ordering::Relaxed);
    if word >> 32 == tid & 0xFFFF_FFFF && (word as u32) & 0xFFFF_0000 == CTX_FAULT {
        slot.store(context_word(tid, CTX_FAULT | kind), Ordering::Relaxed);
    }
}

/// One block request: count, bytes and the time from issue to completion.
pub struct BlockScope {
    start: u64,
    kind: usize,
    bytes: u64,
}

impl BlockScope {
    #[inline(always)]
    pub fn enter(kind: usize, bytes: usize) -> Self {
        if !active() {
            return Self { start: 0, kind, bytes: 0 };
        }
        let (tid, _) = current_ids();
        IO_MARKS[(tid as usize) & (TID_SLOTS - 1)].fetch_add(1, Ordering::Relaxed);
        Self { start: now(), kind: kind.min(2), bytes: bytes as u64 }
    }
}

impl Drop for BlockScope {
    #[inline(always)]
    fn drop(&mut self) {
        if self.start == 0 {
            return;
        }
        BLOCK_COUNT[self.kind].fetch_add(1, Ordering::Relaxed);
        BLOCK_BYTES[self.kind].fetch_add(self.bytes, Ordering::Relaxed);
        BLOCK_TIME[self.kind].fetch_add(now().wrapping_sub(self.start), Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------- images

/// Record the path a file was opened or exec'd by, while started. Process
/// context only.
pub fn note_name(mount: usize, ino: u64, path: &[u8]) {
    if !active() {
        return;
    }
    let mut tables = TABLES.lock();
    let mount = mount as u64;
    if tables.names.iter().any(|name| name.mount == mount && name.ino == ino) {
        return;
    }
    if tables.names.len() >= tables.names.capacity().min(NAME_CAPACITY) {
        tables.names_dropped += 1;
        return;
    }
    let mut name = Name { mount, ino, len: 0, _pad: 0, path: [0; NAME_BYTES] };
    // Keep the end of a long path: the file name is what identifies an image.
    let kept = &path[path.len().saturating_sub(NAME_BYTES)..];
    name.path[..kept.len()].copy_from_slice(kept);
    name.len = kept.len() as u32;
    tables.names.push(name);
}

/// Snapshot the current process's executable file mappings, before an exit or
/// an exec takes them away. Process context only, while started.
pub fn snapshot_current_images() {
    if !active() {
        return;
    }
    let (_, pid) = current_ids();
    let Some(space) = crate::memory::address_space::current() else {
        return;
    };
    let ts = now();
    // Read the mappings first: the table's lock is held only to append.
    let mut found: Vec<Image> = Vec::new();
    {
        let mapping = space.read();
        if found.try_reserve_exact(mapping.vmas.len()).is_err() {
            return;
        }
        for vma in mapping.vmas.iter() {
            if !vma.prot.contains(crate::memory::vma::Protection::EXEC) {
                continue;
            }
            let Some(backing) = vma.backing.as_ref() else {
                continue;
            };
            let (mount, ino, pgoff) = backing.profile_identity(vma.start.as_u64());
            found.push(Image {
                ts,
                pid: pid as u32,
                prot: vma.prot.bits() as u32,
                start: vma.start.as_u64(),
                end: vma.end.as_u64(),
                pgoff,
                mount: mount as u64,
                ino,
            });
        }
    }
    let mut tables = TABLES.lock();
    for image in found {
        // One process's threads each exit: keep one copy of a mapping.
        let recent = tables.images.len().saturating_sub(256);
        if tables.images[recent..].iter().any(|seen| {
            seen.pid == image.pid && seen.start == image.start && seen.end == image.end && seen.ino == image.ino
        }) {
            continue;
        }
        if tables.images.len() >= tables.images.capacity().min(IMAGE_CAPACITY) {
            tables.images_dropped += 1;
            continue;
        }
        tables.images.push(image);
    }
}

// ---------------------------------------------------------------- control

const OP_START: u64 = 0;
const OP_STOP: u64 = 1;
const OP_RESET: u64 = 2;
const OP_DUMP_SIZE: u64 = 3;
const OP_DUMP_READ: u64 = 4;
const OP_STATUS: u64 = 5;
/// The most one dump read copies.
const DUMP_CHUNK: usize = 1 << 20;

const EINVAL: u64 = 22;
const EBUSY: u64 = 16;
const ENOMEM: u64 = 12;
const EFAULT: u64 = 14;

/// `profile(op, a1, a2, a3)`: start, stop, reset, the dump's size, read the
/// dump at an offset into a buffer, or the status (1 while started).
pub fn sys_profile(args: [u64; 6]) -> SyscallResult {
    match args[0] {
        OP_START => start(),
        OP_STOP => stop(),
        OP_RESET => reset(),
        OP_DUMP_SIZE => {
            if active() {
                return SyscallResult::Err(EBUSY);
            }
            SyscallResult::Ok(dump_size() as u64)
        }
        OP_DUMP_READ => dump_read(args[1], args[2], args[3]),
        OP_STATUS => SyscallResult::Ok(u64::from(active())),
        _ => SyscallResult::Err(EINVAL),
    }
}

fn start() -> SyscallResult {
    if active() {
        return SyscallResult::Err(EBUSY);
    }
    if CPUS.iter().any(|cpu| cpu.ring.load(Ordering::Acquire).is_null()) {
        return SyscallResult::Err(ENOMEM);
    }
    let frequency = crate::arch_impl::aarch64::timer::frequency_hz();
    if frequency == 0 {
        return SyscallResult::Err(EINVAL);
    }
    INTERVAL.store((frequency / SAMPLE_HZ).max(1), Ordering::Relaxed);
    let now = now();
    for (index, cpu) in CPUS.iter().enumerate() {
        cpu.ctxsw_start.store(
            crate::tracing::providers::counters::CTX_SWITCH_TOTAL.get_cpu(index),
            Ordering::Relaxed,
        );
        cpu.irq_start.store(
            crate::tracing::providers::counters::IRQ_TOTAL.get_cpu(index),
            Ordering::Relaxed,
        );
        let idle = crate::task::scheduler::is_cpu_idle(index);
        cpu.idle_since.store(if idle { now } else { 0 }, Ordering::Relaxed);
    }
    START.store(now, Ordering::Relaxed);
    STOP.store(0, Ordering::Relaxed);
    ACTIVE.store(true, Ordering::Release);
    SyscallResult::Ok(0)
}

fn stop() -> SyscallResult {
    if !active() {
        return SyscallResult::Err(EINVAL);
    }
    // The controlling process is still running: its images too.
    snapshot_current_images();
    if !ACTIVE.swap(false, Ordering::AcqRel) {
        return SyscallResult::Err(EINVAL);
    }
    let now = now();
    STOP.store(now, Ordering::Relaxed);
    for (index, cpu) in CPUS.iter().enumerate() {
        let since = cpu.idle_since.swap(0, Ordering::Relaxed);
        if since != 0 && now > since {
            cpu.idle_time.fetch_add(now - since, Ordering::Relaxed);
        }
        let switches = crate::tracing::providers::counters::CTX_SWITCH_TOTAL.get_cpu(index);
        cpu.ctxsw.fetch_add(
            switches.saturating_sub(cpu.ctxsw_start.load(Ordering::Relaxed)),
            Ordering::Relaxed,
        );
        let irqs = crate::tracing::providers::counters::IRQ_TOTAL.get_cpu(index);
        cpu.irqs.fetch_add(irqs.saturating_sub(cpu.irq_start.load(Ordering::Relaxed)), Ordering::Relaxed);
    }
    SyscallResult::Ok(0)
}

fn reset() -> SyscallResult {
    if active() {
        return SyscallResult::Err(EBUSY);
    }
    for cpu in CPUS.iter() {
        for field in [
            &cpu.dropped, &cpu.idle_samples, &cpu.ticks, &cpu.irq_time, &cpu.idle_time,
            &cpu.idle_since, &cpu.ctxsw, &cpu.irqs,
        ] {
            field.store(0, Ordering::Relaxed);
        }
        cpu.len.store(0, Ordering::Release);
    }
    for table in [&SYS_COUNT, &SYS_DONE, &SYS_TIME, &SYS_MAX] {
        for slot in table.iter() {
            slot.store(0, Ordering::Relaxed);
        }
    }
    for table in [&FAULT_COUNT, &FAULT_TIME] {
        for slot in table.iter() {
            slot.store(0, Ordering::Relaxed);
        }
    }
    for table in [&BLOCK_COUNT, &BLOCK_BYTES, &BLOCK_TIME] {
        for slot in table.iter() {
            slot.store(0, Ordering::Relaxed);
        }
    }
    let mut tables = TABLES.lock();
    tables.images.clear();
    tables.names.clear();
    tables.images_dropped = 0;
    tables.names_dropped = 0;
    START.store(0, Ordering::Relaxed);
    STOP.store(0, Ordering::Relaxed);
    SyscallResult::Ok(0)
}

/// Writes the part of a byte stream that falls in `[offset, offset + out.len())`.
struct Window<'a> {
    position: u64,
    offset: u64,
    out: &'a mut [u8],
    written: usize,
}

impl Window<'_> {
    fn bytes(&mut self, bytes: &[u8]) {
        let start = self.position;
        let end = start + bytes.len() as u64;
        let window_end = self.offset + self.out.len() as u64;
        if end > self.offset && start < window_end {
            let from = self.offset.max(start);
            let to = window_end.min(end);
            let source = &bytes[(from - start) as usize..(to - start) as usize];
            let at = (from - self.offset) as usize;
            self.out[at..at + source.len()].copy_from_slice(source);
            self.written = self.written.max(at + source.len());
        }
        self.position = end;
    }

    fn u32(&mut self, value: u32) {
        self.bytes(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.bytes(&value.to_le_bytes());
    }

    /// A section of `len` bytes at `data`, skipped without reading when it
    /// does not reach the window.
    ///
    /// # Safety
    /// `data` is readable for `len` bytes.
    unsafe fn raw(&mut self, data: *const u8, len: usize) {
        let window_end = self.offset + self.out.len() as u64;
        if self.position + len as u64 <= self.offset || self.position >= window_end {
            self.position += len as u64;
            return;
        }
        // SAFETY: the caller's contract.
        self.bytes(unsafe { core::slice::from_raw_parts(data, len) });
    }
}

/// The dump, in little-endian byte order:
///
/// ```text
/// header   magic "BXPROF1\0", u32 version, u32 cpus,
///          u64 counter Hz, u64 sample Hz, u64 start, u64 stop (CNTVCT),
///          u32 syscall slots, u32 fault kinds, u32 ring samples, u32 sample bytes,
///          u32 images, u32 names, u32 name bytes, u32 cpu fields,
///          u64 images dropped, u64 names dropped
/// cpus     per CPU, `CPU_FIELDS` u64: samples, dropped, idle samples, sampler
///          ticks, irq time, idle time, context switches, IRQs, then zeros
/// syscalls per slot: u64 count, completed, total time, longest
/// faults   per kind (anon, file-cache, file-io, cow, other): u64 count, time
/// block    read, write, flush: u64 requests, bytes, time
/// images   `Image` records (56 bytes)
/// names    `Name` records (224 bytes)
/// samples  each CPU's `Sample` records (32 bytes), CPU 0 first
/// ```
fn dump_into(window: &mut Window<'_>) {
    let tables = TABLES.lock();
    window.bytes(DUMP_MAGIC);
    window.u32(DUMP_VERSION);
    window.u32(MAX_CPUS as u32);
    window.u64(crate::arch_impl::aarch64::timer::frequency_hz());
    window.u64(SAMPLE_HZ);
    window.u64(START.load(Ordering::Relaxed));
    window.u64(STOP.load(Ordering::Relaxed));
    window.u32(SYSCALL_SLOTS as u32);
    window.u32(FAULT_KINDS as u32);
    window.u32(RING_SAMPLES as u32);
    window.u32(core::mem::size_of::<Sample>() as u32);
    window.u32(tables.images.len() as u32);
    window.u32(tables.names.len() as u32);
    window.u32(NAME_BYTES as u32);
    window.u32(CPU_FIELDS as u32);
    window.u64(tables.images_dropped);
    window.u64(tables.names_dropped);
    for cpu in CPUS.iter() {
        let fields = [
            cpu.len.load(Ordering::Acquire) as u64,
            cpu.dropped.load(Ordering::Relaxed),
            cpu.idle_samples.load(Ordering::Relaxed),
            cpu.ticks.load(Ordering::Relaxed),
            cpu.irq_time.load(Ordering::Relaxed),
            cpu.idle_time.load(Ordering::Relaxed),
            cpu.ctxsw.load(Ordering::Relaxed),
            cpu.irqs.load(Ordering::Relaxed),
        ];
        for field in fields {
            window.u64(field);
        }
        for _ in fields.len()..CPU_FIELDS {
            window.u64(0);
        }
    }
    for slot in 0..SYSCALL_SLOTS {
        window.u64(SYS_COUNT[slot].load(Ordering::Relaxed));
        window.u64(SYS_DONE[slot].load(Ordering::Relaxed));
        window.u64(SYS_TIME[slot].load(Ordering::Relaxed));
        window.u64(SYS_MAX[slot].load(Ordering::Relaxed));
    }
    for kind in 0..FAULT_KINDS {
        window.u64(FAULT_COUNT[kind].load(Ordering::Relaxed));
        window.u64(FAULT_TIME[kind].load(Ordering::Relaxed));
    }
    for kind in 0..3 {
        window.u64(BLOCK_COUNT[kind].load(Ordering::Relaxed));
        window.u64(BLOCK_BYTES[kind].load(Ordering::Relaxed));
        window.u64(BLOCK_TIME[kind].load(Ordering::Relaxed));
    }
    // SAFETY: each table's initialized elements, viewed as bytes.
    unsafe {
        window.raw(
            tables.images.as_ptr().cast(),
            tables.images.len() * core::mem::size_of::<Image>(),
        );
        window.raw(
            tables.names.as_ptr().cast(),
            tables.names.len() * core::mem::size_of::<Name>(),
        );
    }
    drop(tables);
    for cpu in CPUS.iter() {
        let len = cpu.len.load(Ordering::Acquire);
        let ring = cpu.ring.load(Ordering::Acquire);
        if ring.is_null() {
            continue;
        }
        // SAFETY: the first `len` samples are written, and sampling is stopped.
        unsafe { window.raw(ring.cast(), len * core::mem::size_of::<Sample>()) };
    }
}

fn dump_size() -> usize {
    let mut empty: [u8; 0] = [];
    let mut window = Window { position: 0, offset: u64::MAX / 2, out: &mut empty, written: 0 };
    dump_into(&mut window);
    window.position as usize
}

fn dump_read(offset: u64, buffer: u64, len: u64) -> SyscallResult {
    if active() {
        return SyscallResult::Err(EBUSY);
    }
    let len = (len as usize).min(DUMP_CHUNK);
    let mut out: Vec<u8> = Vec::new();
    if out.try_reserve_exact(len).is_err() {
        return SyscallResult::Err(ENOMEM);
    }
    out.resize(len, 0);
    let mut window = Window { position: 0, offset, out: &mut out, written: 0 };
    dump_into(&mut window);
    let written = window.written;
    if written == 0 {
        return SyscallResult::Ok(0);
    }
    match crate::syscall::userptr::write_user_bytes(buffer, out.as_ptr(), written) {
        Ok(()) => SyscallResult::Ok(written as u64),
        Err(_) => SyscallResult::Err(EFAULT),
    }
}
