//! acct(2): process accounting. While it is on, each process that ends
//! appends one acct(5) version 3 record to the accounting file.
//!
//! The record is built under PROCESS_MANAGER when the last thread of the
//! process ends (`note_exit`), stored in the process's own `CpuAccount`
//! (`Slot`), numbered, and linked to the end of the queue (`acct_queue`),
//! so the queue is in termination order and an exit there neither
//! allocates, waits, nor does I/O, and finds no queue limit to drop its
//! record at. Once PROCESS_MANAGER is released the exit starts a work item
//! (`kick`) that appends the queue to the file. One writer at a time,
//! holding the file (`WRITER`), takes records from the front and appends
//! them. acct() switches files at a sequence number (`Queue::set_on`): it
//! holds the file, writes the records numbered below that point to the old
//! file, then installs the new one. acct(NULL) does the same and closes the
//! file. claim-lint:ok: tools/process-needs-host-tests/src/lib.rs
//! (k55_a_burst_past_the_queue_loses_no_record,
//! k55_a_switch_sends_earlier_records_to_the_old_file).
//!
//! Deviations from acct(5), recorded here: accounting is not suspended when
//! the file system runs low on space, and a write that fails loses its
//! records; ac_io, ac_rw and ac_swaps are 0. ac_mem is the resident size
//! averaged over the process's elapsed time, from the address spaces it has
//! left; it is 0 for a process that ends while a CLONE_VM process still runs
//! on its only address space.

use super::acct_queue::{Node, Queue};
use super::acct_record::{self, Exit, AHZ, RECORD_LEN};
use super::privilege::{require, Operation};
use super::{ProcessId, ProcessManager};
use crate::ipc::fd::status_flags::{O_APPEND, O_CLOEXEC, O_NONBLOCK, O_WRONLY};
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::sync::SleepLock;
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{EACCES, ENXIO, ESRCH};
use crate::syscall::SyscallResult;
use crate::task::thread::CpuAccount;
use alloc::sync::Arc;
use crate::tty::ctty::TtyId;
use core::sync::atomic::{AtomicBool, Ordering};

/// Records the writer appends in one write.
const BATCH: usize = 16;

static QUEUE: IrqSpinLock<Queue<Arc<CpuAccount>>> = IrqSpinLock::new(Queue::new());
/// Accounting is on: a hint that spares an exit building a record while it
/// is off. The queue's own flag decides, under its lock.
static ENABLED: AtomicBool = AtomicBool::new(false);
/// A work item is scheduled to write the queue.
static KICKED: AtomicBool = AtomicBool::new(false);
/// The accounting file, opened for appending. Held across each append.
static WRITER: spin::Once<SleepLock<Option<FileDescriptor>>> = spin::Once::new();

fn writer() -> &'static SleepLock<Option<FileDescriptor>> {
    WRITER.call_once(|| SleepLock::new(None))
}

/// A process's queued record: its sequence number, its bytes, and the
/// process queued after it.
pub(crate) struct Slot {
    seq: u64,
    record: [u8; RECORD_LEN],
    next: Option<Arc<CpuAccount>>,
}

/// A process's `Slot` (`CpuAccount::acct`). Taken alone, or inside QUEUE,
/// one cell at a time.
pub(crate) struct Cell(IrqSpinLock<Slot>);

impl Default for Cell {
    fn default() -> Self {
        Self(IrqSpinLock::new(Slot { seq: 0, record: [0; RECORD_LEN], next: None }))
    }
}

impl Cell {
    fn lock(&self) -> crate::sync::IrqSpinLockGuard<'_, Slot> {
        self.0.lock()
    }
}

impl Node for Arc<CpuAccount> {
    fn seq(&self) -> u64 {
        self.acct.lock().seq
    }

    fn take_next(&self) -> Option<Self> {
        self.acct.lock().next.take()
    }

    fn set_next(&self, next: Self) {
        self.acct.lock().next = Some(next);
    }
}

/// The controlling terminal of the process row `pid` belongs to, read before
/// the exit of a session leader gives it up (`tty::ctty::on_exit_locked`),
/// for its record's ac_tty.
pub(crate) fn exit_ctty(manager: &ProcessManager, pid: ProcessId) -> Option<TtyId> {
    if !ENABLED.load(Ordering::Acquire) {
        return None;
    }
    let leader = manager.thread_group_of(pid).map_or(pid, ProcessId::new);
    manager.get_process(leader).and_then(|row| row.ctty)
}

/// Row `pid` has terminated; the caller holds PROCESS_MANAGER. When it was
/// the last row of its process to end, number and queue the process's
/// record, whose terminal is `ctty` (`exit_ctty`).
pub(crate) fn note_exit(manager: &ProcessManager, pid: ProcessId, ctty: Option<TtyId>) {
    if !ENABLED.load(Ordering::Acquire) {
        return;
    }
    let Some(row) = manager.get_process(pid) else {
        return;
    };
    if !row.is_terminated() || manager.group_has_other_live_rows(pid) {
        return;
    }
    let tgid = row.thread_group_id.unwrap_or(pid.as_u64());
    let leader = manager.get_process(ProcessId::new(tgid)).unwrap_or(row);
    // Two rows ending together can each find itself the last one.
    if !leader.cpu.claim_accounting() {
        return;
    }
    let code = leader.exit_code.or(row.exit_code).unwrap_or(0);
    let status = crate::syscall::wait::exit_wait_status(code) as u32;
    let (user_ns, system_ns) = leader.cpu.split_ns();
    let usage = leader.cpu.finished.read();
    let ns_per_tick = 1_000_000_000 / AHZ;
    let now_ms = crate::time::get_monotonic_time();
    let elapsed_ms = now_ms.saturating_sub(leader.start_ms);
    // The Epoch second of boot, as /proc/stat's btime.
    let (real, nanos) = crate::time::get_real_time_ns();
    let (up, frac) = crate::time::get_monotonic_time_ns();
    let boot = real - up as i64 - i64::from(nanos < frac as i64);
    let ppid = leader
        .parent
        .map_or(0, |parent| manager.thread_group_of(parent).unwrap_or(parent.as_u64()));
    let tty = match ctty {
        // tty1 is the console, which processes reach as /dev/console.
        Some(TtyId::Vt(1)) => acct_record::tty(5, 1),
        Some(TtyId::Vt(n)) => acct_record::tty(4, u32::from(n)),
        Some(TtyId::Pty(n)) => acct_record::tty(136, n),
        None => 0,
    };
    let comm = crate::fs::procfs::command_name(&leader.name);
    let record = acct_record::encode(&Exit {
        flags: acct_record::flags(leader.forked_without_exec, leader.cpu.used_privilege(), status),
        tty,
        status,
        uid: leader.cred.uid,
        gid: leader.cred.gid,
        pid: tgid as u32,
        ppid: ppid as u32,
        btime: (boot + (leader.start_ms / 1000) as i64).max(0) as u32,
        etime: elapsed_ms / (1000 / AHZ),
        utime: user_ns / ns_per_tick,
        stime: system_ns / ns_per_tick,
        mem_kb: acct_record::average_kb(leader.cpu.resident_area(), elapsed_ms, usage.maxrss),
        minflt: usage.minor,
        majflt: usage.major,
        comm: acct_record::comm(comm.as_bytes()),
    });
    let mut queue = QUEUE.lock();
    let Some(seq) = queue.admit() else {
        return;
    };
    {
        let mut slot = leader.cpu.acct.lock();
        slot.seq = seq;
        slot.record = record;
    }
    queue.push(leader.cpu.clone());
}

/// Start the writer if records wait. Called with PROCESS_MANAGER released.
pub(crate) fn kick() {
    if !QUEUE.lock().waiting() || KICKED.swap(true, Ordering::AcqRel) {
        return;
    }
    let work = crate::task::workqueue::Work::try_new(
        || {
            // Cleared first: a record queued after the last take starts another.
            KICKED.store(false, Ordering::Release);
            write_queued(&mut writer().lock(), u64::MAX);
        },
        "acct",
    );
    let scheduled = work.is_ok_and(crate::task::workqueue::schedule_work);
    if !scheduled {
        // The next exit, or acct(), writes them.
        KICKED.store(false, Ordering::Release);
    }
}

/// Append the queued records numbered below `limit` to `file`, in order.
/// The caller holds `WRITER`.
fn write_queued(file: &mut Option<FileDescriptor>, limit: u64) {
    let mut batch = [0u8; RECORD_LEN * BATCH];
    loop {
        // The processes leave the queue under its lock and are released
        // after it, since one may be the last holder of its account.
        let mut taken: [Option<Arc<CpuAccount>>; BATCH] = Default::default();
        let mut n = 0;
        {
            let mut queue = QUEUE.lock();
            while n < BATCH {
                let Some(process) = queue.pop(limit) else {
                    break;
                };
                batch[n * RECORD_LEN..(n + 1) * RECORD_LEN].copy_from_slice(&process.acct.lock().record);
                taken[n] = Some(process);
                n += 1;
            }
        }
        drop(taken);
        if n == 0 {
            return;
        }
        append(file.as_ref(), &batch[..n * RECORD_LEN]);
    }
}

fn append(file: Option<&FileDescriptor>, bytes: &[u8]) {
    if let Some(entry) = file {
        if let FdKind::RegularFile(regular) = &entry.kind {
            // A failed write loses these records (see the module comment).
            let description = entry.open_description();
            let _ = crate::syscall::handlers::write_regular_file(regular, &description, false, u64::MAX, bytes, false);
        }
    }
}

/// acct(filename): append a record for each process that ends to the
/// regular file `filename`, or with NULL stop. Privileged.
pub fn sys_acct(filename: u64) -> SyscallResult {
    match acct(filename) {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

fn acct(filename: u64) -> Result<(), u64> {
    require(Operation::Accounting)?;
    let entry = if filename == 0 { None } else { Some(open_target(filename)?) };
    let on = entry.is_some();
    let mut file = writer().lock();
    // Exits numbered from here on go to the new file; with accounting off
    // they are not recorded.
    let limit = {
        let mut queue = QUEUE.lock();
        ENABLED.store(on, Ordering::Release);
        queue.set_on(on)
    };
    // The records numbered before the switch are in the queue already, and
    // go to the old file first.
    write_queued(&mut file, limit);
    let old = core::mem::replace(&mut *file, entry);
    drop(file);
    drop(old);
    if on {
        // Exits after the switch point may already wait for the new file.
        kick();
    }
    Ok(())
}

/// Open `filename` for appending and take the descriptor out of the
/// caller's table. Anything but a regular file is EACCES, as is a FIFO no
/// process reads (ENXIO from the nonblocking open).
fn open_target(filename: u64) -> Result<FileDescriptor, u64> {
    let flags = O_WRONLY | O_APPEND | O_NONBLOCK | O_CLOEXEC;
    let fd = match crate::syscall::fs::sys_open(filename, flags, 0) {
        SyscallResult::Ok(fd) => fd as i32,
        SyscallResult::Err(errno) if errno == ENXIO as u64 => return Err(EACCES as u64),
        SyscallResult::Err(errno) => return Err(errno),
    };
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let taken = crate::process::with_process_manager(|manager| {
        let (_, process) = manager.find_process_by_thread_mut(tid)?;
        let regular = matches!(process.fd_table.get(fd)?.kind, FdKind::RegularFile(_));
        regular.then(|| process.fd_table.close(fd).ok()).flatten()
    })
    .flatten();
    match taken {
        Some(entry) => Ok(entry),
        None => {
            // Closed as close(2) closes it, for a FIFO's or device's own rules.
            let _ = crate::syscall::pipe::sys_close(fd);
            Err(EACCES as u64)
        }
    }
}
