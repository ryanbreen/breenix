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
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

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
    let here = crate::task::scheduler::current_cpu();
    let cpu = if here == 1 { 2 } else { 1 };
    if cpu >= crate::task::scheduler::online_cpus() {
        return Err("the probe needs a third CPU");
    }
    let elf = crate::memory::process_memory::valid_executable_fixture();
    let pid = {
        let mut guard = crate::process::manager();
        let manager = guard.as_mut().ok_or("no process manager")?;
        manager.create_process(String::from(name), &elf).map_err(|_| "could not create the probe's process")?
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
    for vma in mapping.vmas.iter_mut() {
        if vma.start.as_u64() == VMA_START {
            vma.reservation = 0;
        }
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
    crate::per_cpu_aarch64::preempt_disable();
    let _ = super::context_switch::quiesce_probe_ttbr0_for_test(thread_id, root);
    super::context_switch::schedule_terminated_from_exit(thread_id)
}

/// Release the reservation if it still stands, wait for the probe to end,
/// and remove its row.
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
    let mut retired = alloc::vec::Vec::new();
    let reclaim = {
        let mut guard = crate::process::manager();
        let manager = guard.as_mut().ok_or("no process manager")?;
        let process = manager.get_process_mut(probe.pid).ok_or("the probe's process is gone")?;
        let reclaim = crate::task::process_task::defer_process_resources(process);
        crate::task::process_task::release_process_resources(process);
        manager.remove_from_ready_queue(probe.pid);
        retired.push(manager.remove_process(probe.pid));
        reclaim
    };
    // The removed row is dropped with no process-manager lock held.
    drop(retired);
    crate::task::process_task::enqueue_process_reclaim(reclaim);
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
