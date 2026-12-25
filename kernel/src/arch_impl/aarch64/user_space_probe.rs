//! E2.9's kernel tests that need a user address space
//! (docs/plans/e2-sleepable-contexts.md, the E2.9 section; the #3377
//! review's M7 and M8).
//!
//! Each test creates a process and runs a probe as that process's main
//! thread, in kernel mode on the process's page tables, the way a thread
//! inside a syscall runs: the scheduler installs the process's TTBR0 for it
//! at each dispatch, so a fault taken after the probe parked resolves
//! against the probe's own space.
//!
//! The fixed interleaving comes from a VMA whose mmap is still installing
//! its pages (`Vma::reservation`): a fault on one of its absent pages waits
//! for the space's next exclusive section (`memory::fault::mapping_fault`).
//! The probe touches such a page; the test reads what the probe did while
//! the reservation stands, then clears it under the mapping lock exclusive,
//! whose release moves the space's change sequence and wakes a fault parked
//! on it.
use crate::memory::address_space::AddressSpace;
use crate::process::ProcessId;
use crate::test_framework::registry::TestResult;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

/// The reserved VMA: four pages in the mmap window, private and anonymous.
const VMA_START: u64 = crate::memory::layout::MMAP_REGION_START + 0x0100_0000;
const VMA_PAGES: u64 = 4;
const VMA_END: u64 = VMA_START + VMA_PAGES * 4096;
/// The token of the mmap the VMA's pages wait for; any nonzero value.
const RESERVATION: u64 = 0xE29;

/// A probe thread and the process it runs in.
struct Probe {
    pid: ProcessId,
    tid: u64,
    space: Arc<AddressSpace>,
}

/// Create a process, add the reserved VMA to its space, and start its main
/// thread at `entry(thread id, pid)` in kernel mode on a CPU other than this
/// one and CPU 0 (which `kernel_main` holds while the boot tests run).
/// `configure` sees the row before the thread starts.
fn start_probe(
    name: &str,
    entry: extern "C" fn(u64, u64) -> !,
    configure: impl FnOnce(&mut crate::process::Process),
) -> Result<Probe, &'static str> {
    start_probe_on(probe_cpu()?, name, entry, configure)
}

/// A CPU other than this one and CPU 0 for a probe.
fn probe_cpu() -> Result<usize, &'static str> {
    let here = crate::task::scheduler::current_cpu();
    let cpu = if here == 1 { 2 } else { 1 };
    if cpu >= crate::task::scheduler::online_cpus() {
        return Err("the probe needs a third CPU");
    }
    Ok(cpu)
}

/// `start_probe` on `cpu`.
fn start_probe_on(
    cpu: usize,
    name: &str,
    entry: extern "C" fn(u64, u64) -> !,
    configure: impl FnOnce(&mut crate::process::Process),
) -> Result<Probe, &'static str> {
    let elf = crate::memory::process_memory::valid_executable_fixture();
    // The row's exit's room, reserved outside PROCESS_MANAGER (E1-13c).
    let reclaim_room = crate::task::process_task::reserve_process_reclaim();
    let pid = {
        let mut guard = crate::process::manager();
        let manager = guard.as_mut().ok_or("no process manager")?;
        reclaim_room.map_err(|_| "reclaim room refused")
            .and_then(|room| manager.create_process(String::from(name), &elf, room))
            .map_err(|_| "could not create the probe's process")?
    };
    let (tid, space, thread) = {
        let mut guard = crate::process::manager();
        let manager = guard.as_mut().ok_or("no process manager")?;
        let process = manager.get_process_mut(pid).ok_or("the probe's process is gone")?;
        configure(process);
        let space = process.address_space.clone().ok_or("the probe's process has no address space")?;
        let thread = process.main_thread.as_mut().ok_or("the probe's process has no main thread")?;
        let stack_top = thread.kernel_stack_top.ok_or("the probe's thread has no kernel stack")?;
        thread.context = crate::task::thread::CpuContext::new_kernel_thread(entry as u64, stack_top.as_u64());
        thread.context.x0 = thread.id;
        thread.context.x1 = pid.as_u64();
        // Dispatched as a thread inside a syscall: on the process's TTBR0.
        thread.blocked_in_syscall = true;
        (thread.id, space, Box::new(thread.clone()))
    };
    {
        let mut mapping = space.write();
        if mapping.vmas.iter().any(|vma| vma.start.as_u64() < VMA_END && VMA_START < vma.end.as_u64()) {
            return Err("the probe's VMA range is already mapped");
        }
        mapping.vmas.try_reserve(1).map_err(|_| "no room for the probe's VMA")?;
        let mut vma = crate::memory::vma::Vma::new(
            crate::memory::arch_stub::VirtAddr::new(VMA_START),
            crate::memory::arch_stub::VirtAddr::new(VMA_END),
            crate::memory::vma::Protection::from_bits_truncate(
                crate::memory::vma::Protection::READ.bits() | crate::memory::vma::Protection::WRITE.bits(),
            ),
            crate::memory::vma::MmapFlags::from_bits_truncate(
                crate::memory::vma::MmapFlags::PRIVATE.bits() | crate::memory::vma::MmapFlags::ANONYMOUS.bits(),
            ),
        );
        vma.reservation = RESERVATION;
        mapping.push_vma(vma);
    }
    crate::task::scheduler::spawn_on_cpu_for_test(thread, cpu);
    Ok(Probe { pid, tid, space })
}

/// End the reservation: its mmap has installed what it is going to, and the
/// exclusive release wakes a fault waiting on the space.
fn release_reservation(space: &AddressSpace) {
    let mut mapping = space.write();
    if let Some(id) = mapping.vmas.containing(VMA_START)
        .filter(|&id| mapping.vmas.get(id).start.as_u64() == VMA_START)
    {
        mapping.vmas.clear_reservation(id);
    }
}

/// Whether the space maps the page holding `address`.
fn page_present(space: &AddressSpace, address: u64) -> bool {
    space
        .tables()
        .table
        .as_deref()
        .is_some_and(|table| table.translate(crate::memory::arch_stub::VirtAddr::new(address)).is_some())
}

/// Whether thread `tid` is blocked.
fn blocked(tid: u64) -> bool {
    crate::task::scheduler::with_thread_mut(tid, |thread| thread.state.is_blocked()).unwrap_or(false)
}

/// Wait, yielding, until `done` or `budget_ns` passes; whether `done`.
fn wait_until(budget_ns: u64, mut done: impl FnMut() -> bool) -> bool {
    let deadline = now_ns().saturating_add(budget_ns);
    while !done() {
        if now_ns() >= deadline {
            return false;
        }
        crate::task::scheduler::yield_current();
    }
    true
}

/// End the probe thread as the syscall exit ends a thread: its root out of
/// this CPU's TTBR0, then terminated. Interrupts enabled, depth 0.
fn exit_probe(thread_id: u64) -> ! {
    let root = crate::memory::address_space::current_for_fault().map_or(0, |space| space.root());
    crate::per_cpu_aarch64::preemption_hold();
    let _ = super::context_switch::quiesce_probe_ttbr0_for_test(thread_id, root);
    super::context_switch::schedule_terminated_from_exit(thread_id)
}

/// Release the reservation if it still stands, wait for the probe to end,
/// remove its row, and wait until its receipt has retired.
///
/// The probes run in the serial stage, alone. Leaving their receipt queued
/// would hand it to a later test: the fork/exit pairing test, for one,
/// refuses to start on a queue that is not empty and counts each root it
/// drains.
fn finish_probe(probe: Probe) -> Result<(), &'static str> {
    release_reservation(&probe.space);
    let tid = probe.tid;
    let ended = wait_until(5_000_000_000, || {
        crate::task::scheduler::with_thread_mut(tid, |thread| {
            thread.state == crate::task::thread::ThreadState::Terminated
        })
        .unwrap_or(true)
    });
    if !ended {
        return Err("the probe thread did not end");
    }
    crate::task::scheduler::clear_cpu_affinity_for_test(tid);
    drop(probe.space);
    // The busy-CPU reclaim oracle's retirement, which the teardown censuses
    // already count, rather than another row destructor of its own.
    crate::task::reclaim_busy_oracle::retire_through_exit_path(probe.pid)?;
    // The reclaim daemon drains it once each online CPU has crossed a scheduler
    // boundary past the receipt's fence; the nudge drives those boundaries.
    let pid = probe.pid.as_u64();
    let retired = wait_until(5_000_000_000, || {
        crate::task::scheduler::nudge_retirement_grace_for_test();
        crate::task::process_task::boot_reclaim_locations(pid) == (false, false)
    });
    if !retired {
        return Err("the probe's receipt did not retire");
    }
    Ok(())
}

fn now_ns() -> u64 {
    let (secs, nanos) = crate::time::get_monotonic_time_ns();
    (secs as u64).saturating_mul(1_000_000_000).saturating_add(nanos as u64)
}

// ============================================================ M8: nofault

/// 0 not ended, 1 copied, 2 EFAULT, 3 another error.
static NOFAULT_END: AtomicU8 = AtomicU8::new(0);
static NOFAULT_COPYING: AtomicBool = AtomicBool::new(false);
static NOFAULT_MASKED: AtomicBool = AtomicBool::new(false);

/// The offset the copy writes at, inside the VMA's first page.
const NOFAULT_OFFSET: u64 = 0x100;

extern "C" fn nofault_probe_entry(thread_id: u64, _pid: u64) -> ! {
    let bytes = [0xE2u8; 64];
    // SAFETY: masked for the copy only, as its callers run it.
    unsafe { super::cpu::disable_interrupts() };
    NOFAULT_MASKED.store(!crate::arch_interrupts_enabled(), Ordering::SeqCst);
    NOFAULT_COPYING.store(true, Ordering::SeqCst);
    let result =
        crate::syscall::userptr::write_user_bytes_nofault(VMA_START + NOFAULT_OFFSET, bytes.as_ptr(), bytes.len());
    NOFAULT_COPYING.store(false, Ordering::SeqCst);
    // SAFETY: restores the probe's state from before the copy.
    unsafe { super::cpu::enable_interrupts() };
    NOFAULT_END.store(
        match result {
            Ok(()) => 1,
            Err(14) => 2,
            Err(_) => 3,
        },
        Ordering::SeqCst,
    );
    exit_probe(thread_id)
}

/// A nofault user copy (`write_user_bytes_nofault`, interrupts masked, as
/// its callers run it) whose fault would have to wait -- the page belongs to
/// an mmap still installing it -- takes the user-copy routine's fault exit
/// and returns EFAULT, without parking, while the reservation stands, and
/// installs no page. `memory::fault::busy_refaults` is what sends it there:
/// with that answer a refault, the copy refaults until the reservation ends
/// and then completes.
pub fn nofault_copy_that_would_wait_takes_its_fixup() -> TestResult {
    NOFAULT_END.store(0, Ordering::SeqCst);
    NOFAULT_COPYING.store(false, Ordering::SeqCst);
    NOFAULT_MASKED.store(false, Ordering::SeqCst);
    let probe = match start_probe("e29_nofault_probe", nofault_probe_entry, |_| {}) {
        Ok(probe) => probe,
        Err(reason) => return TestResult::Fail(reason),
    };
    let tid = probe.tid;
    let mut parked = false;
    let ended_reserved = wait_until(2_000_000_000, || {
        parked |= NOFAULT_COPYING.load(Ordering::SeqCst) && blocked(tid);
        parked || NOFAULT_END.load(Ordering::SeqCst) != 0
    }) && !parked;
    let installed = page_present(&probe.space, VMA_START + NOFAULT_OFFSET);
    release_reservation(&probe.space);
    let ended = wait_until(5_000_000_000, || NOFAULT_END.load(Ordering::SeqCst) != 0);
    let end = NOFAULT_END.load(Ordering::SeqCst);
    if let Err(reason) = finish_probe(probe) {
        return TestResult::Fail(reason);
    }
    if !ended {
        return TestResult::Fail("the nofault copy never returned");
    }
    if !NOFAULT_MASKED.load(Ordering::SeqCst) {
        return TestResult::Fail("the probe's copy did not run with interrupts masked");
    }
    if parked {
        return TestResult::Fail("the nofault copy parked on the mmap still installing its page");
    }
    if !ended_reserved {
        return TestResult::Fail("the nofault copy did not return while its page was still reserved");
    }
    if end == 1 {
        return TestResult::Fail("the nofault copy completed instead of taking its fault exit");
    }
    if end != 2 {
        return TestResult::Fail("the nofault copy failed with an error other than EFAULT");
    }
    if installed {
        return TestResult::Fail("the nofault copy installed the reserved page");
    }
    TestResult::Pass
}

// ===================================================== M7: a signal frame

/// The interrupted user context the probe's return carries, and the caught
/// action it delivers SIGUSR1 to: with SA_RESTORER, so the delivery writes
/// the frame and no trampoline. The addresses are recorded, not executed.
const USER_PC: u64 = 0x0040_0000;
const USER_SP: u64 = VMA_END - 0x40;
const HANDLER: u64 = 0x0040_1000;
const RESTORER: u64 = 0x0040_1004;

static FRAME_PUBLISHED: AtomicBool = AtomicBool::new(false);
static FRAME_RETURNING: AtomicBool = AtomicBool::new(false);
static FRAME_DONE: AtomicBool = AtomicBool::new(false);
static FRAME_ELR: AtomicU64 = AtomicU64::new(0);
static FRAME_X0: AtomicU64 = AtomicU64::new(0);
static FRAME_SP: AtomicU64 = AtomicU64::new(0);
static FRAME_SAVED_PC: AtomicU64 = AtomicU64::new(0);
static FRAME_SAVED_SP: AtomicU64 = AtomicU64::new(0);
static FRAME_PENDING: AtomicBool = AtomicBool::new(true);
static FRAME_AGAIN_UNCHANGED: AtomicBool = AtomicBool::new(false);
static FRAME_RESTARTS: AtomicU64 = AtomicU64::new(0);

/// Where the frame for a return at `USER_SP` goes: below it, 16-byte
/// aligned (`signal::delivery::install_planned_frame`, SA_RESTORER).
fn expected_frame_sp() -> u64 {
    (USER_SP - crate::signal::SignalFrame::SIZE as u64) & !0xF
}

/// The user word at `address`, read with this thread's page tables.
fn user_word(address: u64) -> u64 {
    let mut word = 0u64;
    let _ = crate::syscall::userptr::read_user_bytes(&mut word as *mut u64 as *mut u8, address, 8);
    word
}

/// One return to EL0 through `frame` as the IRQ return makes it: interrupts
/// masked, at the thread's depth, into the continuation `boot.S` calls after
/// `handle_irq`. Returns SP_EL0 as the return leaves it.
fn return_to_user(frame: &mut super::exception_frame::Aarch64ExceptionFrame) -> u64 {
    // SAFETY: masked for the continuation's entry, as `irq_handler` calls it.
    unsafe { super::cpu::disable_interrupts() };
    crate::signal::user_work::aarch64_user_work(frame);
    let sp = super::context::read_sp_el0();
    // SAFETY: back to the probe's own state.
    unsafe { super::cpu::enable_interrupts() };
    sp
}

extern "C" fn frame_probe_entry(thread_id: u64, pid: u64) -> ! {
    use crate::signal::constants::SIGUSR1;
    // SAFETY: the probe runs with interrupts enabled between its returns.
    unsafe { super::cpu::enable_interrupts() };
    // Real publication: the kill path marks the thread's return work.
    crate::syscall::signal::signal_process_from_kernel(ProcessId::new(pid), SIGUSR1);
    FRAME_PUBLISHED.store(
        crate::per_cpu_aarch64::current_thread().is_some_and(|thread| thread.needs_user_return_check()),
        Ordering::SeqCst,
    );
    // SAFETY: the frame's fields are plain u64s, for which zeroed bytes are
    // a valid value; the fields that matter are set below.
    let mut frame: super::exception_frame::Aarch64ExceptionFrame = unsafe { core::mem::zeroed() };
    frame.elr = USER_PC;
    frame.spsr = 0; // EL0t, interrupts enabled
    frame.x19 = 0xE29;
    // SAFETY: SP_EL0 is this user thread's stack pointer, which the return
    // under test reads and moves.
    unsafe { super::context::write_sp_el0(USER_SP) };
    let restarts = crate::memory::address_space::fault_restarts().0;
    FRAME_RETURNING.store(true, Ordering::SeqCst);
    let sp = return_to_user(&mut frame);
    FRAME_RETURNING.store(false, Ordering::SeqCst);
    FRAME_RESTARTS.store(crate::memory::address_space::fault_restarts().0.saturating_sub(restarts), Ordering::SeqCst);
    FRAME_ELR.store(frame.elr, Ordering::SeqCst);
    FRAME_X0.store(frame.x0, Ordering::SeqCst);
    FRAME_SP.store(sp, Ordering::SeqCst);
    let context = sp + core::mem::offset_of!(crate::signal::SignalFrame, uc.uc_mcontext) as u64;
    FRAME_SAVED_PC.store(
        user_word(context + core::mem::offset_of!(crate::signal::SigContext, pc) as u64),
        Ordering::SeqCst,
    );
    FRAME_SAVED_SP.store(
        user_word(context + core::mem::offset_of!(crate::signal::SigContext, sp) as u64),
        Ordering::SeqCst,
    );
    let pending = crate::process::manager()
        .as_ref()
        .and_then(|manager| manager.get_process(ProcessId::new(pid)))
        .is_none_or(|process| process.signals.is_pending(SIGUSR1));
    FRAME_PENDING.store(pending, Ordering::SeqCst);
    // A second return: the delivered signal is not delivered again.
    let elr = frame.elr;
    let again = return_to_user(&mut frame);
    FRAME_AGAIN_UNCHANGED.store(again == sp && frame.elr == elr, Ordering::SeqCst);
    FRAME_DONE.store(true, Ordering::SeqCst);
    exit_probe(thread_id)
}

/// A caught signal published by the kill path to a thread returning to EL0,
/// whose frame lands on pages an mmap is still installing: the IRQ return's
/// continuation writes the frame in task context, the write faults and
/// parks until the mmap's exclusive section ends, then restarts and
/// completes, and the handler is entered exactly once -- SP_EL0 one frame
/// down, the frame recording the interrupted PC and SP, the signal no longer
/// pending, a second return leaving ELR and SP_EL0 alone. With the frame written
/// through the nofault copy, as before E2.9, the write takes its fault exit
/// instead of parking and the signal stays pending.
pub fn caught_signal_frame_fault_parks_and_completes_once() -> TestResult {
    use crate::signal::constants::{SA_RESTORER, SIGUSR1};
    for flag in [&FRAME_PUBLISHED, &FRAME_RETURNING, &FRAME_DONE, &FRAME_AGAIN_UNCHANGED] {
        flag.store(false, Ordering::SeqCst);
    }
    FRAME_PENDING.store(true, Ordering::SeqCst);
    for word in [&FRAME_ELR, &FRAME_X0, &FRAME_SP, &FRAME_SAVED_PC, &FRAME_SAVED_SP, &FRAME_RESTARTS] {
        word.store(0, Ordering::SeqCst);
    }
    let action = crate::signal::SignalAction { handler: HANDLER, flags: SA_RESTORER, restorer: RESTORER, mask: 0 };
    let probe = match start_probe("e29_frame_probe", frame_probe_entry, |process| {
        process.signals.set_handler(SIGUSR1, action);
    }) {
        Ok(probe) => probe,
        Err(reason) => return TestResult::Fail(reason),
    };
    let tid = probe.tid;
    let mut parked = false;
    wait_until(2_000_000_000, || {
        parked |= FRAME_RETURNING.load(Ordering::SeqCst) && blocked(tid);
        parked || FRAME_DONE.load(Ordering::SeqCst)
    });
    let installed_while_parked = parked && page_present(&probe.space, expected_frame_sp());
    release_reservation(&probe.space);
    let done = wait_until(5_000_000_000, || FRAME_DONE.load(Ordering::SeqCst));
    if let Err(reason) = finish_probe(probe) {
        return TestResult::Fail(reason);
    }
    if !done {
        return TestResult::Fail("the probe's return to user mode never finished");
    }
    if !FRAME_PUBLISHED.load(Ordering::SeqCst) {
        return TestResult::Fail("the kill did not mark the thread's return work");
    }
    if !parked {
        return TestResult::Fail("the signal frame's write did not park on the page its mmap was installing");
    }
    if installed_while_parked {
        return TestResult::Fail("the frame's page was installed while its fault was parked");
    }
    if FRAME_ELR.load(Ordering::SeqCst) != HANDLER {
        return TestResult::Fail("the return did not enter the signal handler");
    }
    if FRAME_X0.load(Ordering::SeqCst) != SIGUSR1 as u64 {
        return TestResult::Fail("the handler was not entered with the signal's number");
    }
    if FRAME_SP.load(Ordering::SeqCst) != expected_frame_sp() {
        return TestResult::Fail("the user stack pointer did not move down by exactly one frame");
    }
    if FRAME_SAVED_PC.load(Ordering::SeqCst) != USER_PC || FRAME_SAVED_SP.load(Ordering::SeqCst) != USER_SP {
        return TestResult::Fail("the frame does not record the interrupted context");
    }
    if FRAME_PENDING.load(Ordering::SeqCst) {
        return TestResult::Fail("the signal is still pending after its frame was committed");
    }
    if !FRAME_AGAIN_UNCHANGED.load(Ordering::SeqCst) {
        return TestResult::Fail("a second return to user mode delivered the signal again");
    }
    if FRAME_RESTARTS.load(Ordering::SeqCst) == 0 {
        return TestResult::Fail("no fault restarted after its wait");
    }
    TestResult::Pass
}

// ============================== E2.10a: a converted syscall is preempted

/// A named point inside a syscall where the E2.10a kernel test asks for a
/// reschedule.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SyscallPoint {
    /// `sys_getpid`, its result computed and not yet returned.
    GetPid = 1,
}

/// The thread whose next pass through the point acts, and the point.
static POINT_TID: AtomicU64 = AtomicU64::new(0);
static POINT_ARMED: AtomicU8 = AtomicU8::new(0);
/// The preemption depth the probe held at the point; `u64::MAX` before it.
static POINT_DEPTH: AtomicU64 = AtomicU64::new(u64::MAX);
/// Whether the rival had run when the probe was back at the point.
static POINT_PREEMPTED: AtomicBool = AtomicBool::new(false);
/// The rival: a kernel thread pinned to the probe's CPU, parked until the
/// point lets it go. It records the CPU it ran on, plus one.
static RIVAL_QUEUE: crate::task::waitqueue::WaitQueue = crate::task::waitqueue::WaitQueue::new();
static RIVAL_GO: AtomicBool = AtomicBool::new(false);
static RIVAL_RAN_ON: AtomicU64 = AtomicU64::new(0);
/// The syscall's return register and the thread the probe was after it.
static SYSCALL_X0: AtomicU64 = AtomicU64::new(0);
static SYSCALL_TID_AFTER: AtomicU64 = AtomicU64::new(0);
static SYSCALL_DONE: AtomicBool = AtomicBool::new(false);

/// ARM64's getpid number.
const NR_GETPID: u64 = 172;

/// How long the point waits for the rival to run after it asks for the
/// reschedule. On the braked path the rival cannot run here until the
/// syscall returns, so this bounds the red result.
const POINT_WAIT_NS: u64 = 1_000_000_000;

/// The point inside the syscall: once, for the armed thread, release the
/// rival onto this CPU's queue, set `resched_wanted`, and take a reschedule
/// SGI, as an interrupt arriving here would. A preemptible syscall is
/// switched out to the rival there and resumes; a braked one keeps the CPU,
/// and the rival has not run when the bounded wait ends.
pub fn syscall_point(point: SyscallPoint) {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return;
    };
    if POINT_TID.load(Ordering::SeqCst) != tid
        || POINT_ARMED.compare_exchange(point as u8, 0, Ordering::SeqCst, Ordering::SeqCst).is_err()
    {
        return;
    }
    // The depth as the park contract reads it (`park::context_inputs`).
    let depth = crate::task::park::context_inputs().depth;
    POINT_DEPTH.store(depth as u64, Ordering::SeqCst);
    RIVAL_GO.store(true, Ordering::SeqCst);
    RIVAL_QUEUE.notify_all();
    let cpu = super::cpu::cpu_id() as u8;
    crate::per_cpu_aarch64::set_resched_wanted(true);
    super::gic::send_sgi(super::constants::SGI_RESCHEDULE as u8, cpu);
    let start = crate::arch_read_timestamp();
    while RIVAL_RAN_ON.load(Ordering::SeqCst) == 0
        && crate::arch_ticks_to_nanos(crate::arch_read_timestamp().wrapping_sub(start)) < POINT_WAIT_NS
    {
        core::hint::spin_loop();
    }
    POINT_PREEMPTED.store(RIVAL_RAN_ON.load(Ordering::SeqCst) != 0, Ordering::SeqCst);
}

/// The probe: getpid through the syscall body (`handle_el0_syscall`), with
/// the level `rust_syscall_handler_aarch64` takes before it, from a frame as
/// `svc` leaves it.
extern "C" fn syscall_probe_entry(thread_id: u64, _pid: u64) -> ! {
    // SAFETY: the probe runs with interrupts enabled, as a syscall entry
    // leaves them once the frame is saved.
    unsafe { super::cpu::enable_interrupts() };
    // SAFETY: the frame's fields are plain u64s, for which zeroed bytes are
    // a valid value; the fields that matter are set below.
    let mut frame: super::exception_frame::Aarch64ExceptionFrame = unsafe { core::mem::zeroed() };
    frame.x8 = NR_GETPID;
    frame.elr = USER_PC;
    frame.spsr = 0; // EL0t, interrupts enabled
    POINT_TID.store(thread_id, Ordering::SeqCst);
    POINT_ARMED.store(SyscallPoint::GetPid as u8, Ordering::SeqCst);
    crate::per_cpu_aarch64::preemption_hold();
    super::syscall_entry::handle_el0_syscall(&mut frame);
    SYSCALL_X0.store(frame.x0, Ordering::SeqCst);
    SYSCALL_TID_AFTER.store(crate::task::scheduler::current_thread_id().unwrap_or(0), Ordering::SeqCst);
    SYSCALL_DONE.store(true, Ordering::SeqCst);
    exit_probe(thread_id)
}

/// A converted syscall is preempted inside its handler and resumes with its
/// result intact (design §8, "E2.10a-f", the fixed-point kernel test).
///
/// A process's thread runs getpid through the real syscall body. At the
/// named point in `sys_getpid`, after the result is computed, it releases a
/// rival kernel thread pinned to its own CPU, sets `resched_wanted` and takes
/// a reschedule SGI. Under the syscall brake the exit keeps the thread on its
/// CPU and the rival cannot run until the syscall returns, so the point sees
/// that it has not run. getpid is class a, preemptible from E2.10a: the exit
/// switches the thread out at depth 0, the rival runs on that CPU, and the
/// thread resumes and returns its own pid.
pub fn converted_syscall_is_preempted_and_resumes_intact() -> TestResult {
    for flag in [&POINT_PREEMPTED, &RIVAL_GO, &SYSCALL_DONE] {
        flag.store(false, Ordering::SeqCst);
    }
    for word in [&POINT_TID, &RIVAL_RAN_ON, &SYSCALL_X0, &SYSCALL_TID_AFTER] {
        word.store(0, Ordering::SeqCst);
    }
    POINT_ARMED.store(0, Ordering::SeqCst);
    POINT_DEPTH.store(u64::MAX, Ordering::SeqCst);
    if crate::syscall::SyscallNumber::from_u64(NR_GETPID) != Some(crate::syscall::SyscallNumber::GetPid) {
        return TestResult::Fail("ARM64 syscall 172 is not getpid");
    }
    let cpu = match probe_cpu() {
        Ok(cpu) => cpu,
        Err(reason) => return TestResult::Fail(reason),
    };
    let rival = crate::task::kthread::kthread_run_on_cpu(
        || {
            while !RIVAL_GO.load(Ordering::SeqCst) {
                let _ = crate::task::park::wait(
                    &RIVAL_QUEUE,
                    || RIVAL_GO.load(Ordering::SeqCst),
                    None,
                    crate::task::park::WaitMode::Uninterruptible,
                );
            }
            RIVAL_RAN_ON.store(super::cpu::cpu_id() + 1, Ordering::SeqCst);
        },
        "e210a_rival",
        cpu,
    );
    let rival = match rival {
        Ok(rival) => rival,
        Err(_) => return TestResult::Fail("could not start the rival thread"),
    };
    let probe = match start_probe_on(cpu, "e210a_syscall_probe", syscall_probe_entry, |_| {}) {
        Ok(probe) => probe,
        Err(reason) => {
            RIVAL_GO.store(true, Ordering::SeqCst);
            RIVAL_QUEUE.notify_all();
            let _ = crate::task::kthread::kthread_join(&rival);
            return TestResult::Fail(reason);
        }
    };
    let pid = probe.pid.as_u64();
    let tid = probe.tid;
    let done = wait_until(5_000_000_000, || SYSCALL_DONE.load(Ordering::SeqCst));
    // The rival is released by the point; if the probe did not reach it,
    // release it here so it can be joined.
    RIVAL_GO.store(true, Ordering::SeqCst);
    RIVAL_QUEUE.notify_all();
    let finished = finish_probe(probe);
    if crate::task::kthread::kthread_join(&rival).is_err() {
        return TestResult::Fail("could not join the rival thread");
    }
    if let Err(reason) = finished {
        return TestResult::Fail(reason);
    }
    if !done {
        return TestResult::Fail("the probe's syscall never returned");
    }
    if POINT_DEPTH.load(Ordering::SeqCst) == u64::MAX {
        return TestResult::Fail("the probe's syscall did not reach the point in sys_getpid");
    }
    if !POINT_PREEMPTED.load(Ordering::SeqCst) {
        return TestResult::Fail(
            "the syscall kept its CPU at the point: the rival on its CPU had not run when the reschedule's wait ended",
        );
    }
    if RIVAL_RAN_ON.load(Ordering::SeqCst) != cpu as u64 + 1 {
        return TestResult::Fail("the rival ran on a CPU other than the probe's");
    }
    if POINT_DEPTH.load(Ordering::SeqCst) != 0 {
        return TestResult::Fail("the syscall held a preemption level at the point");
    }
    if SYSCALL_X0.load(Ordering::SeqCst) != pid {
        return TestResult::Fail("the preempted getpid did not return its process's pid");
    }
    if SYSCALL_TID_AFTER.load(Ordering::SeqCst) != tid {
        return TestResult::Fail("the probe resumed as another thread");
    }
    TestResult::Pass
}
