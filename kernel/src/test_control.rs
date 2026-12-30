//! Suite-mode test controls: system call 415 (`docs/gui/gpu.md` section 1.8, which takes
//! the latch and ops from BreenGL's contract, section 21).
//!
//! The controls exist in the production kernel and are reachable only in a suite boot: the
//! kernel latches them on when the first program it designates as PID 1 is a suite binary
//! (`/sbin/suite-*`), before any user code runs, and nothing changes the latch afterwards.
//! In every other boot each op is ENOSYS; in a suite boot only root may use them (EPERM).
//! The latch and the caller are checked before an argument is decoded.
//!
//! The points defined here are the GPU effort's, 19 to 31, and BreenGL's, 1 to 18
//! (`breengel_abi::tc_point`); the GPU core builds BreenGL's 2 `irq-hold` and 3
//! `emit-diagnostic` too (`docs/gui/gpu-abi.md`), plus users point 32 `cred-orphan`
//! and window points 33-35 (including native `display-output-perturb`). Each is a branch in the real
//! code path that asks `take` (or `take_if`) whether its point is armed; both read the
//! latch first, so outside a suite boot a point costs one load and cannot fire while
//! disabled. A point is one-shot: it affects the next occurrence of its event, counts one firing and
//! disarms itself. Fallible submission preparation reserves points 22 and 28, counting
//! them only when queued and restoring their arm when preparation fails.

use core::sync::atomic::{AtomicBool, Ordering};

use gpu_abi::{test_control as tc_op, test_point, Plain, TcArm, TcFired};

use crate::syscall::errno::{EAGAIN, EBUSY, EFAULT, EINVAL, ENOSYS, EPERM};
use crate::syscall::SyscallResult;

mod exec_stall;
mod resident_census;

/// Whether test controls are enabled for this boot. Written once, by `latch_init_program`.
static ENABLED: AtomicBool = AtomicBool::new(false);
/// Whether the latch has been decided. The first designation decides it for the boot.
static DECIDED: AtomicBool = AtomicBool::new(false);

/// The path prefix of a suite binary.
const SUITE_PREFIX: &[u8] = b"/sbin/suite-";

/// Decide the latch from the program the ARM64 init launcher has designated as PID 1,
/// before publishing its thread. The first call decides the latch for the boot.
pub fn latch_init_program(exe_path: &[u8]) {
    if DECIDED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let suite = exe_path.starts_with(SUITE_PREFIX);
        if suite {
            crate::memory::heap_holders::start();
        }
        ENABLED.store(suite, Ordering::Release);
    }
}

/// Whether test controls are enabled in this boot.
#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

/// The users effort's point, armed with a thread ID: that thread's next credential
/// lookup (`fs::permissions::Credentials::current`) finds no process.
pub const CRED_ORPHAN: u32 = test_point::CRED_ORPHAN;

/// Whether `point` is defined by BreenGL, the GPU effort or the users effort.
fn defined(point: u32) -> bool {
    breengel_abi::tc_point::defined(point)
        || test_point::defined(point)
}
const POINTS: usize = breengel_abi::tc_point::LAST as usize + 1;

mod point;
use point::Point;
pub use point::Reservation;

static POINT_TABLE: [Point; POINTS] = [const { Point::new() }; POINTS];

/// Reserve a one-shot while fallible preparation runs. Dropping it leaves it armed;
/// `fire` commits the firing at the point's effect: validator refusal for point 24,
/// queued device work for points 22 and 28. These reserve across fallible preparation;
/// device points reserve in that order and outside the core lock.
pub fn reserve(point: u32, target: u64) -> Option<Reservation<'static>> {
    if !enabled() { return None; }
    Point::reserve(POINT_TABLE.get(point as usize)?, target, |_| true)
}

/// Fire a matching one-shot immediately at its event.
#[inline]
pub fn take(point: u32, target: u64) -> Option<u64> {
    take_if(point, target, |_| true)
}

#[inline]
pub fn take_if(point: u32, target: u64, wanted: impl Fn(u64) -> bool) -> Option<u64> {
    if !enabled() { return None; }
    Some(Point::reserve(POINT_TABLE.get(point as usize)?, target, wanted)?.fire())
}

/// `emit-diagnostic` (section 22): write the fixed 32-byte payload once through writer `path`
/// (`breengel_abi::emit_path`). The window system call calls this when the point fires for the
/// calling thread; an unknown path writes nothing.
pub fn emit_diagnostic(path: u64) {
    use breengel_abi::{emit_path as p, EMIT_DIAGNOSTIC_PAYLOAD as PAYLOAD};
    use crate::serial_writer::Writer;
    let Ok(text) = core::str::from_utf8(PAYLOAD) else {
        return;
    };
    match path {
        p::SERIAL_PRINTLN => crate::serial_println!("{}", text),
        p::LOG_WARN => log::warn!(target: "test_control", "{}", text),
        p::WRITE_BYTE => {
            for &byte in PAYLOAD.iter() {
                crate::serial::write_byte(Writer::Kernel, byte);
            }
        }
        p::WRITE_BYTES_ATOMIC => crate::serial::write_bytes_atomic(Writer::Kernel, PAYLOAD),
        p::TRY_PRINT => {
            #[cfg(target_arch = "x86_64")]
            emit_try_print(text);
            #[cfg(not(target_arch = "x86_64"))]
            let _ = crate::serial::try_print(format_args!("{}", text));
        }
        p::WRITE_STR_BOUNDED => crate::serial::write_str_bounded(text),
        p::LOG_PRINT => crate::serial::_log_print(format_args!("{}", text)),
        p::NOTICE => {
            // Posted here and written out by whichever thread writes output next.
            static NODE: crate::log_notice::Node = crate::log_notice::Node::new();
            NODE.post_again(text);
        }
        p::EMERGENCY_PRINT => {
            let _ = crate::serial::emergency_print(format_args!("{}", text));
        }
        _ => {}
    }
}

/// The suite's producer needs an accepted write. The x86 nonblocking writer can
/// refuse contention; retry it for at most 100 ms without substituting another
/// path or attributing bytes that were not written.
#[cfg(target_arch = "x86_64")]
fn emit_try_print(text: &str) {
    let until = crate::signal::monotonic_nanos().saturating_add(100_000_000);
    loop {
        if crate::serial::try_print(format_args!("{}", text)).is_ok()
            || crate::signal::monotonic_nanos() > until { break; }
        crate::task::scheduler::yield_current();
        core::hint::spin_loop();
    }
}

fn caller_is_root() -> bool {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return false;
    };
    crate::process::with_process_manager(|manager| {
        manager
            .find_process_by_thread(tid)
            .is_some_and(|(_, process)| process.cred.has(crate::process::capability::SYS_ADMIN, crate::process::user_ns::Over::First))
    })
    .unwrap_or(false)
}

fn err(errno: i32) -> SyscallResult {
    SyscallResult::Err(errno as u64)
}

fn read_arg<T: Plain>(arg: u64, len: u64) -> Result<T, i32> {
    if len != core::mem::size_of::<T>() as u64 {
        return Err(EINVAL);
    }
    crate::syscall::userptr::copy_from_user(arg as *const crate::gpu::Argument<T>).map(|given| given.0).map_err(|_| EFAULT)
}

/// `test_control(op, arg, len)`.
pub fn sys_test_control(op: u64, arg: u64, len: u64) -> SyscallResult {
    if !enabled() {
        return err(ENOSYS);
    }
    if op == u64::from(tc_op::RESIDENT_CENSUS) {
        return resident_census::control(arg, len);
    }
    if !caller_is_root() {
        return err(EPERM);
    }
    let Ok(op) = u32::try_from(op) else {
        return err(EINVAL);
    };
    match op {
        tc_op::STATE => SyscallResult::Ok(1),
        tc_op::ARM => {
            let a: TcArm = match read_arg(arg, len) {
                Ok(a) => a,
                Err(e) => return err(e),
            };
            if a.reserved != 0 || !defined(a.point) {
                return err(EINVAL);
            }
            if a.point == breengel_abi::tc_point::DISPLAY_OUTPUT_PERTURB
                && !crate::gpu::dev::output_perturb_supported()
            {
                return err(EINVAL);
            }
            let p = &POINT_TABLE[a.point as usize];
            if a.point == breengel_abi::tc_point::INPUT_REPORT_SKIPPED {
                crate::arch_without_interrupts(|| p.arm(a.target, a.param));
            } else { p.arm(a.target, a.param); }
            SyscallResult::Ok(0)
        }
        tc_op::DISARM_ALL => {
            crate::arch_without_interrupts(|| {
                for p in POINT_TABLE.iter() { p.disarm(); }
            });
            if let Err(errno) = crate::gpu::dev::restore_output_perturbation() {
                return err(errno);
            }
            // A case's measurements start clean: the IRQ-masked gauges restart at 0.
            crate::tracing::providers::gpu::reset_irq_masked();
            crate::tracing::providers::window::reset_irq_masked();
            SyscallResult::Ok(0)
        }
        tc_op::FIRED => {
            let mut f: TcFired = match read_arg(arg, len) {
                Ok(f) => f,
                Err(e) => return err(e),
            };
            if f.reserved != 0 || !defined(f.point) {
                return err(EINVAL);
            }
            f.count = if f.point == breengel_abi::tc_point::INPUT_REPORT_SKIPPED {
                crate::arch_without_interrupts(|| POINT_TABLE[f.point as usize].fired())
            } else { POINT_TABLE[f.point as usize].fired() };
            match crate::syscall::userptr::copy_to_user(arg as *mut TcFired, &f) {
                Ok(()) => SyscallResult::Ok(0),
                Err(_) => err(EFAULT),
            }
        }
        // A suite's memory reading counts what the suite retained, not what
        // the kernel's caches keep by design (DEV-139): the block cache's
        // clean entries, then the slab pages their release left in the
        // magazines. What a release skips (an entry in use, in flight or
        // dirty, or a busy slab lock), a later one could give back and so
        // offset a leak between two readings, so an incomplete release is
        // EAGAIN and the runner takes no reading until one is complete.
        // The GPU core's tables give back the room a peak left (DEV-144(2)(b))
        // between two slab releases (DEV-153(3)), and with them the window
        // registry's tables and, on x86-64, the native resource registry and
        // upload rows (DEV-345(3)B). A table's exact copy below a
        // page is a slab object, and from a CPU's magazine it would take the
        // last object of its class freed there, whose page the slab release
        // could otherwise give back. With the magazines released first, it
        // comes from a slab that already holds live objects where one has
        // room. Preemption stays off until the copy, so no thread fills this
        // CPU's magazines in between. A first release that left a magazine
        // with a CPU skips the copy: the copy could take a round from it and
        // keep that page, and the retry after EAGAIN, finding the tables
        // exact, would not copy again and so would not give it back. The
        // second slab release and the span release then free what the copies
        // left.
        // Last, each span arena's kept empty span beside another span
        // (DEV-141(3)): a suite whose peak needed one more span on a CPU
        // leaves one kept, 512 pages, by design. An arena's only span goes
        // too when it is empty; spans holding a live block stay, with the
        // whole pages of their free extents unmapped and their frames freed
        // (DEV-345(2)), and each arena records its slack for the reading
        // (DEV-144(2)). The kernel stacks kept for the next threads
        // (`kernel_stack::release_kept`) go with them, 32 pages each.
        tc_op::RELEASE_CACHES => {
            if arg != 0 || len != 0 {
                return err(EINVAL);
            }
            // A storage mount's own caches first (DEV-139): BreenFS's
            // decoded nodes and inode chunks stay within their budgets until
            // released, as the block cache's clean entries do.
            if !crate::fs::vfs::release_fs_caches() {
                return err(EAGAIN);
            }
            let block = crate::block::cache_kernel::release_clean();
            if !crate::fs::vfs::release_path_cache() {
                return err(EAGAIN);
            }
            crate::per_cpu::preemption_hold();
            let magazines = crate::memory::kmem::release_slab_caches();
            let gpu = magazines && crate::gpu::release_table_spare();
            let windows = magazines && crate::window::release_spare();
            let threads = magazines && crate::task::release_spare();
            crate::per_cpu::preemption_release();
            let slab = crate::memory::kmem::release_slab_caches();
            let spans = crate::memory::large::release_kept_spans();
            let stacks = crate::memory::kernel_stack::release_kept();
            if block.kept != 0 || !magazines || !gpu || !windows || !threads || !slab || !spans || !stacks {
                return err(EAGAIN);
            }
            SyscallResult::Ok(block.released as u64)
        }
        tc_op::STALL_EXEC => stall_exec_control(arg, len),
        // Op 4 is reserved. There is no operation that changes the latch.
        _ => err(EINVAL),
    }
}

/// Op 7's slot: the one process held inside its next exec's image population.
static EXEC_STALL: exec_stall::ExecStall = exec_stall::ExecStall::new();
/// Where a held exec parks; a release wakes it.
static EXEC_STALL_WAKE: crate::task::waitqueue::WaitQueue = crate::task::waitqueue::WaitQueue::new();

const _: () = {
    use gpu_abi::stall_exec as abi;
    assert!(exec_stall::IDLE == abi::IDLE && exec_stall::ARMED == abi::ARMED);
    assert!(exec_stall::STALLED == abi::STALLED && exec_stall::KILLED == abi::KILLED);
    assert!(exec_stall::RELEASED == abi::RELEASED && exec_stall::UNHELD == abi::UNHELD);
};

/// `STALL_EXEC` (root, `arg` a `TcStallExec`): arm a process, report its
/// state, or release it. One process is armed at a time.
fn stall_exec_control(arg: u64, len: u64) -> SyscallResult {
    use gpu_abi::{stall_exec as action, TcStallExec};
    let request: TcStallExec = match read_arg(arg, len) {
        Ok(request) => request,
        Err(e) => return err(e),
    };
    if request.state != 0 {
        return err(EINVAL);
    }
    match request.action {
        action::ARM => {
            if request.pid == 0 || request.pid > exec_stall::MAX_PID {
                return err(EINVAL);
            }
            match EXEC_STALL.arm(request.pid) {
                Ok(()) => SyscallResult::Ok(0),
                Err(exec_stall::Busy) => err(EBUSY),
            }
        }
        action::STATE => {
            let reply = TcStallExec {
                state: EXEC_STALL.state(request.pid),
                ..request
            };
            match crate::syscall::userptr::copy_to_user(arg as *mut TcStallExec, &reply) {
                Ok(()) => SyscallResult::Ok(0),
                Err(_) => err(EFAULT),
            }
        }
        action::RELEASE => {
            if EXEC_STALL.release() {
                EXEC_STALL_WAKE.notify_all();
            }
            SyscallResult::Ok(0)
        }
        _ => err(EINVAL),
    }
}

/// Op 7's point, in `file_map::ExecImage::populate`: the process op 7 armed
/// waits here, with the population it has made held, until a release or a
/// kill; a kill is `Killed`, and the exec fails with EINTR. Any other process,
/// and each process outside a suite boot, passes at once.
pub(crate) fn exec_stall() -> Result<(), exec_stall::Killed> {
    if !enabled() {
        return Ok(());
    }
    let pid = crate::memory::address_space::current_pid();
    EXEC_STALL.hold(pid, |held| {
        use crate::task::park::{wait, WaitEnd, WaitMode};
        loop {
            match wait(&EXEC_STALL_WAKE, || !held(), None, WaitMode::Killable) {
                Ok(WaitEnd::Killed) => return exec_stall::Wait::Killed,
                Ok(WaitEnd::NoMemory) | Err(_) => return exec_stall::Wait::Unheld,
                Ok(_) if !held() => return exec_stall::Wait::Released,
                Ok(_) => {}
            }
        }
    })
}

mod input_replay;
pub(crate) use input_replay::{input_report_allowed, InputReplay};
