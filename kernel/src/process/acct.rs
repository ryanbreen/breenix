//! acct(2): process accounting. While it is on, each process that ends
//! appends one acct(5) version 3 record to the accounting file.
//!
//! The record is built under PROCESS_MANAGER when the last thread of the
//! process ends (`note_exit`) and queued in a fixed ring, so an exit neither
//! allocates nor does I/O there. Once PROCESS_MANAGER is released, the exit
//! path starts a work item (`kick`) that appends the queue to the file.
//! acct(NULL) writes what is queued before it turns accounting off.
//!
//! Deviations from acct(5), recorded here: accounting is not suspended when
//! the file system runs low on space, and a write that fails loses its
//! records, as does an exit that finds the queue full; ac_mem is the peak
//! resident size, where the page asks for an average; ac_io, ac_rw and
//! ac_swaps are 0.

use super::acct_record::{self, Exit, AHZ, RECORD_LEN};
use super::privilege::{require, Operation};
use super::{ProcessId, ProcessManager};
use crate::ipc::fd::status_flags::{O_APPEND, O_CLOEXEC, O_NONBLOCK, O_WRONLY};
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{EACCES, ENXIO, ESRCH};
use crate::syscall::SyscallResult;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Records an exit may queue before the writer catches up.
const QUEUE_LEN: usize = 256;
/// Records the writer appends in one write.
const BATCH: usize = 16;

struct Queue {
    records: [[u8; RECORD_LEN]; QUEUE_LEN],
    head: usize,
    len: usize,
}

impl Queue {
    const fn new() -> Self {
        Self { records: [[0; RECORD_LEN]; QUEUE_LEN], head: 0, len: 0 }
    }

    fn push(&mut self, record: [u8; RECORD_LEN]) {
        if self.len < QUEUE_LEN {
            self.records[(self.head + self.len) % QUEUE_LEN] = record;
            self.len += 1;
        }
    }

    /// Move up to BATCH records, oldest first, into `out`: how many.
    fn take(&mut self, out: &mut [u8; RECORD_LEN * BATCH]) -> usize {
        let n = self.len.min(BATCH);
        for (i, slot) in out.chunks_exact_mut(RECORD_LEN).take(n).enumerate() {
            slot.copy_from_slice(&self.records[(self.head + i) % QUEUE_LEN]);
        }
        self.head = (self.head + n) % QUEUE_LEN;
        self.len -= n;
        n
    }
}

static QUEUE: IrqSpinLock<Queue> = IrqSpinLock::new(Queue::new());
/// The accounting file, opened for appending.
static TARGET: IrqSpinLock<Option<FileDescriptor>> = IrqSpinLock::new(None);
static ENABLED: AtomicBool = AtomicBool::new(false);
/// A work item is scheduled to write the queue.
static KICKED: AtomicBool = AtomicBool::new(false);
/// Writers that may hold records taken off the queue and not yet written.
static WRITERS: AtomicUsize = AtomicUsize::new(0);

/// Row `pid` has terminated; the caller holds PROCESS_MANAGER. When it was
/// the last row of its process to end, queue the process's record.
pub(crate) fn note_exit(manager: &ProcessManager, pid: ProcessId) {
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
    // The Epoch second of boot, as /proc/stat's btime.
    let (real, nanos) = crate::time::get_real_time_ns();
    let (up, frac) = crate::time::get_monotonic_time_ns();
    let boot = real - up as i64 - i64::from(nanos < frac as i64);
    let ppid = leader
        .parent
        .map_or(0, |parent| manager.thread_group_of(parent).unwrap_or(parent.as_u64()));
    let tty = match leader.ctty {
        // tty1 is the console, which processes reach as /dev/console.
        Some(crate::tty::ctty::TtyId::Vt(1)) => acct_record::tty(5, 1),
        Some(crate::tty::ctty::TtyId::Vt(n)) => acct_record::tty(4, u32::from(n)),
        Some(crate::tty::ctty::TtyId::Pty(n)) => acct_record::tty(136, n),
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
        etime: now_ms.saturating_sub(leader.start_ms) / (1000 / AHZ),
        utime: user_ns / ns_per_tick,
        stime: system_ns / ns_per_tick,
        mem_kb: usage.maxrss,
        minflt: usage.minor,
        majflt: usage.major,
        comm: acct_record::comm(comm.as_bytes()),
    });
    QUEUE.lock().push(record);
}

/// Start the writer if records wait. Called with PROCESS_MANAGER released.
pub(crate) fn kick() {
    if QUEUE.lock().len == 0 || KICKED.swap(true, Ordering::AcqRel) {
        return;
    }
    let work = crate::task::workqueue::Work::try_new(
        || {
            // Cleared first: a record queued after the last take starts another.
            KICKED.store(false, Ordering::Release);
            write_queue();
        },
        "acct",
    );
    let scheduled = work.is_ok_and(crate::task::workqueue::schedule_work);
    if !scheduled {
        // The next exit, or acct(NULL), writes them.
        KICKED.store(false, Ordering::Release);
    }
}

/// Append the queued records to the accounting file.
fn write_queue() {
    let mut batch = [0u8; RECORD_LEN * BATCH];
    loop {
        WRITERS.fetch_add(1, Ordering::AcqRel);
        let n = QUEUE.lock().take(&mut batch);
        if n != 0 {
            append(&batch[..n * RECORD_LEN]);
        }
        WRITERS.fetch_sub(1, Ordering::AcqRel);
        if n == 0 {
            return;
        }
    }
}

fn append(bytes: &[u8]) {
    let target = TARGET.lock().as_ref().and_then(|entry| match &entry.kind {
        FdKind::RegularFile(file) => Some((file.clone(), entry.open_description())),
        _ => None,
    });
    if let Some((file, description)) = target {
        // A failed write loses these records (see the module comment).
        let _ = crate::syscall::handlers::write_regular_file(&file, &description, false, u64::MAX, bytes, false);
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
    if filename == 0 {
        ENABLED.store(false, Ordering::Release);
        // What exited while accounting was on is written before it stops.
        write_queue();
        while WRITERS.load(Ordering::Acquire) != 0 {
            crate::task::scheduler::yield_current();
        }
        let old = TARGET.lock().take();
        drop(old);
        return Ok(());
    }
    let entry = open_target(filename)?;
    // Records queued for the previous file go to it first.
    write_queue();
    let old = TARGET.lock().replace(entry);
    drop(old);
    ENABLED.store(true, Ordering::Release);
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
