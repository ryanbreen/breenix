//! Watching another process's system calls, for peekfd: ptrace(2) with
//! system-call stops, and wait4(2) for the stops.
//!
//! The requests, options, and register layouts are the rust-lang libc crate's
//! `PTRACE_*`, `user_regs_struct`, and `__WALL` bindings for Linux. Every
//! request here reads the other process; none changes its registers or
//! memory. A host without Linux's ptrace(2) answers ENOSYS.
use crate::calls::{call, number};
use std::io;

const PTRACE_PEEKDATA: usize = 2;
const PTRACE_ATTACH: usize = 16;
const PTRACE_DETACH: usize = 17;
const PTRACE_SYSCALL: usize = 24;
const PTRACE_SETOPTIONS: usize = 0x4200;

const PTRACE_O_TRACESYSGOOD: usize = 1;
const PTRACE_O_TRACEFORK: usize = 2;
const PTRACE_O_TRACEVFORK: usize = 4;
const PTRACE_O_TRACECLONE: usize = 8;
const PTRACE_O_TRACEEXEC: usize = 16;

/// SIGSTOP, which a newly traced thread stops with (signal(7)).
pub const STOP: i32 = 19;
const SIGTRAP: i32 = 5;

/// The numbers of read(2) and write(2) on this architecture.
#[cfg(target_arch = "x86_64")]
pub const READ_WRITE: [u64; 2] = [0, 1];
#[cfg(not(target_arch = "x86_64"))]
pub const READ_WRITE: [u64; 2] = [63, 64];

/// Start tracing a thread, which then stops: PTRACE_ATTACH.
pub fn attach(thread: i32) -> io::Result<()> {
    // SAFETY: the request takes a process ID and no pointer of ours. Std has
    // no ptrace.
    unsafe { call(number::PTRACE, [PTRACE_ATTACH, thread as usize, 0, 0, 0, 0]) }.map(drop)
}

/// Stop tracing a stopped thread and let it run: PTRACE_DETACH.
pub fn detach(thread: i32, signal: i32) -> io::Result<()> {
    // SAFETY: the request takes two integers and no pointer.
    unsafe { call(number::PTRACE, [PTRACE_DETACH, thread as usize, 0, signal as usize, 0, 0]) }.map(drop)
}

/// Let a stopped thread run to its next system-call stop, with a signal to
/// deliver or 0: PTRACE_SYSCALL.
pub fn resume(thread: i32, signal: i32) -> io::Result<()> {
    // SAFETY: the request takes two integers and no pointer.
    unsafe { call(number::PTRACE, [PTRACE_SYSCALL, thread as usize, 0, signal as usize, 0, 0]) }.map(drop)
}

/// Mark system-call stops and new programs, and trace new children and threads
/// too when `follow` is set:
/// PTRACE_SETOPTIONS.
pub fn set_options(thread: i32, follow: bool) -> io::Result<()> {
    let children = PTRACE_O_TRACEFORK | PTRACE_O_TRACEVFORK | PTRACE_O_TRACECLONE;
    let options = PTRACE_O_TRACESYSGOOD | PTRACE_O_TRACEEXEC | if follow { children } else { 0 };
    // SAFETY: the request takes two integers and no pointer.
    unsafe { call(number::PTRACE, [PTRACE_SETOPTIONS, thread as usize, 0, options, 0, 0]) }.map(drop)
}

/// A system call as a stopped thread's registers show it. At the exit stop,
/// `result` is what the call returned, and aarch64 has overwritten the first
/// argument with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Registers {
    pub number: u64,
    pub args: [u64; 3],
    pub result: i64,
}

/// The registers of a stopped thread: PTRACE_GETREGS.
#[cfg(target_arch = "x86_64")]
pub fn registers(thread: i32) -> io::Result<Registers> {
    const PTRACE_GETREGS: usize = 12;
    // struct user_regs_struct: 27 words. rax is word 10, rdx 12, rsi 13, rdi
    // 14, and orig_rax 15.
    let mut words = [0u64; 27];
    let args = [PTRACE_GETREGS, thread as usize, 0, words.as_mut_ptr() as usize, 0, 0];
    // SAFETY: the request writes one 27-word record to the live array.
    unsafe { call(number::PTRACE, args) }?;
    Ok(Registers {
        number: words[15],
        args: [words[14], words[13], words[12]],
        result: words[10] as i64,
    })
}

/// The registers of a stopped thread: PTRACE_GETREGSET with NT_PRSTATUS.
#[cfg(not(target_arch = "x86_64"))]
pub fn registers(thread: i32) -> io::Result<Registers> {
    const PTRACE_GETREGSET: usize = 0x4204;
    const NT_PRSTATUS: usize = 1;
    // struct user_regs_struct: x0 to x30, sp, pc, and pstate.
    let mut words = [0u64; 34];
    // struct iovec: a base and a length.
    let mut vector = [words.as_mut_ptr() as usize, 34 * 8];
    let args = [PTRACE_GETREGSET, thread as usize, NT_PRSTATUS, vector.as_mut_ptr() as usize, 0, 0];
    // SAFETY: the request writes at most the 272 bytes that the live iovec
    // gives it, all in the live array, and then the length in the iovec.
    unsafe { call(number::PTRACE, args) }?;
    Ok(Registers {
        number: words[8],
        args: [words[0], words[1], words[2]],
        result: words[0] as i64,
    })
}

/// Read `len` bytes of a stopped thread's memory, up to the first word the
/// kernel refuses: PTRACE_PEEKDATA.
pub fn read_memory(thread: i32, address: u64, len: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut at = address & !7;
    let skip = (address - at) as usize;
    while bytes.len() < skip.saturating_add(len) {
        let mut word = 0u64;
        let args = [PTRACE_PEEKDATA, thread as usize, at as usize, &mut word as *mut u64 as usize, 0, 0];
        // SAFETY: the system call reads the other process's memory, which it
        // checks, and writes one word to the live local.
        if unsafe { call(number::PTRACE, args) }.is_err() {
            break;
        }
        bytes.extend(word.to_ne_bytes());
        let Some(next) = at.checked_add(8) else { break };
        at = next;
    }
    bytes.truncate(skip.saturating_add(len));
    bytes.drain(..skip.min(bytes.len()));
    bytes
}

/// A change in a traced thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// It entered or left a system call.
    SystemCall,
    /// It runs a new program, and is about to leave execve(2).
    Program,
    /// A signal is to be delivered, or 0 for none. This is SIGTRAP at a system
    /// call too where [`set_options`] was refused.
    Signal(i32),
    /// It ended.
    Gone,
}

/// The stop a wait status describes.
fn stop(status: i32) -> Stop {
    // waitpid(2): a stopped process has 0x7f in the low byte, the signal in
    // the next, and ptrace(2) puts its event in the third.
    if status & 0xff != 0x7f {
        return Stop::Gone;
    }
    match (status >> 8 & 0xff, status >> 16) {
        // PTRACE_EVENT_EXEC.
        (SIGTRAP, 4) => Stop::Program,
        // PTRACE_O_TRACESYSGOOD sets the bit.
        (signal, 0) if signal == SIGTRAP | 0x80 => Stop::SystemCall,
        (signal, 0) => Stop::Signal(signal),
        _ => Stop::Signal(0),
    }
}

/// Wait for the next stop of any traced thread, or of `thread` alone. ECHILD
/// means that none is left, and EINTR that a signal came first.
pub fn wait(thread: Option<i32>) -> io::Result<(i32, Stop)> {
    // Threads as well as children of any kind.
    const WALL: usize = 0x4000_0000;
    let mut status = 0i32;
    let args = [thread.unwrap_or(-1) as isize as usize, &mut status as *mut i32 as usize, WALL, 0, 0, 0];
    // SAFETY: wait4(2) writes one int to the live local, and takes a null
    // usage record. Std waits only for a child it spawned.
    let id = unsafe { call(number::WAIT4, args) }?;
    Ok((id as i32, stop(status)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_statuses_become_stops() {
        let stopped = |signal: i32| signal << 8 | 0x7f;
        assert_eq!(stop(0), Stop::Gone);
        assert_eq!(stop(9), Stop::Gone);
        assert_eq!(stop(stopped(5 | 0x80)), Stop::SystemCall);
        assert_eq!(stop(stopped(5)), Stop::Signal(5));
        assert_eq!(stop(stopped(5) | 1 << 16), Stop::Signal(0));
        assert_eq!(stop(stopped(5) | 4 << 16), Stop::Program);
        assert_eq!(stop(stopped(15)), Stop::Signal(15));
        assert_eq!(stop(stopped(19)), Stop::Signal(19));
    }
}
