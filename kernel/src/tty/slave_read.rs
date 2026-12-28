//! Slave-side terminal reads with POSIX canonical and MIN/TIME semantics.
use super::ctty::TtyRef;
use super::jobctl::{self, JobOp};
use super::line_discipline::{EOF_MARKER, MAX_CANON};
use super::pty::PtyPair;
use crate::ipc::wait::{wait_on, IpcDeadline, WaitEnd};
use crate::syscall::{errno, SyscallResult};
use alloc::sync::Arc;
use core::sync::atomic::Ordering;

fn now_ns() -> u64 {
    let (s, ns) = crate::time::get_monotonic_time_ns();
    s.saturating_mul(1_000_000_000).saturating_add(ns)
}

/// `opened` is the description's open-clock stamp: once the slave is revoked
/// from it (`tty::revoke`), the read takes no more input and returns end of file.
pub fn read(pair: &Arc<PtyPair>, buf_ptr: u64, count: u64, nonblocking: bool, opened: u64) -> SyscallResult {
    if count == 0 {
        return SyscallResult::Ok(0);
    }
    if pair.master_closed() || pair.revoked_since(opened) { return SyscallResult::Ok(0); }
    let terminal = TtyRef::Pty(pair.clone());
    if let Err(e) = jobctl::check(&terminal, JobOp::Read) {
        return SyscallResult::Err(e as u64);
    }
    let count = count.min(MAX_CANON as u64) as usize;
    let input_epoch = pair.ldisc.lock().input_epoch();
    let mut read = super::line_discipline::ReadState::default();
    let mut line = [0; MAX_CANON];
    loop {
        let front = match jobctl::check(&terminal, JobOp::Read) {
            Ok(front) => front,
            Err(e) => return SyscallResult::Err(e as u64),
        };
        let mut ldisc = pair.ldisc.lock();
        if pair.master_closed() || pair.revoked_since(opened) { return SyscallResult::Ok(0); }
        if terminal.fg_pgrp() != front { continue; }
        let available = ldisc.bytes_available();
        if read.ready(ldisc.termios(), count, available, ldisc.has_data(), now_ns())
            || (nonblocking && available > 0)
        {
            if let Err(e) = super::check_read_range(buf_ptr, count.min(ldisc.next_read())) {
                return SyscallResult::Err(e as u64);
            }
            // One hold takes the whole read, so it never joins two lines.
            let taken = ldisc.read(&mut line[..count]);
            drop(ldisc);
            // They made room, also when their copy faults.
            if taken != Ok(0) {
                pair.times.was_read();
                pair.master_writers.notify_all();
            }
            return match taken.and_then(|n| super::copy_read(buf_ptr, &line[..n])) {
                Ok(n) => SyscallResult::Ok(n as u64),
                Err(EOF_MARKER) => SyscallResult::Ok(0),
                Err(e) => SyscallResult::Err(e as u64),
            };
        }
        let observed = input_epoch.load(Ordering::Acquire);
        drop(ldisc);
        if nonblocking {
            return SyscallResult::Err(errno::EAGAIN as u64);
        }
        // Capture the sequence under ldisc, release it, then register under
        // the waitqueue lock. An intervening input/settings change prevents
        // sleep; producers release their object lock before waking this queue.
        let deadline = read.deadline.map_or(IpcDeadline::Never, IpcDeadline::Monotonic);
        match wait_on(&pair.slave_readers, &deadline, || {
            !pair.master_closed() && !pair.revoked_since(opened) && input_epoch.load(Ordering::Acquire) == observed
        }) {
            WaitEnd::Woken | WaitEnd::TimedOut => {}
            WaitEnd::Interrupted(e) => return SyscallResult::Err(e),
        }
    }
}
