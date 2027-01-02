//! seccomp(2), prctl(2)'s two seccomp requests, and what a filter's verdict
//! does to a system call (`process::seccomp` has the filters and the sources;
//! `docs/users/seccomp.md` lists what is a stub).

use super::errno::{EINVAL, EOPNOTSUPP, ESRCH};
use super::userptr::{copy_from_user, read_user_bytes};
use super::SyscallResult;
use crate::process::privilege::{self, Operation};
use crate::process::seccomp::{data, has_action, Compiler, Insn, Verdict};
use crate::signal::constants::SIGSYS;
use crate::signal::ThreadSignals;
use crate::task::thread::current_thread_signals;

/// seccomp(2)'s operations.
const SET_MODE_FILTER: u32 = 1;
const GET_ACTION_AVAIL: u32 = 2;
/// SECCOMP_FILTER_FLAG_TSYNC: give the filters to the process's other threads
/// too, or to none. SECCOMP_FILTER_FLAG_TSYNC_ESRCH: when one cannot take them,
/// fail with ESRCH and not with that thread's number.
const FLAG_TSYNC: u32 = 1;
const FLAG_TSYNC_ESRCH: u32 = 16;
/// SECCOMP_FILTER_FLAG_SPEC_ALLOW: do not turn the Speculative Store Bypass
/// mitigation on for the thread. Breenix does not have that mitigation, so the
/// flag asks for what is already so.
const FLAG_SPEC_ALLOW: u32 = 4;

const PR_GET_SECCOMP: u32 = 21;
const PR_SET_SECCOMP: u32 = 22;
/// The mode PR_SET_SECCOMP takes and PR_GET_SECCOMP reports for filters.
const MODE_FILTER: u64 = 2;

/// struct sock_fprog.
#[repr(C)]
#[derive(Clone, Copy)]
struct UserProgram {
    len: u16,
    insns: u64,
}

/// seccomp(operation, flags, args). These are stubs, and fail with the error
/// the page gives for an operation or a flag the kernel does not know, EINVAL:
/// SECCOMP_SET_MODE_STRICT, SECCOMP_GET_NOTIF_SIZES, and the filter flags LOG,
/// NEW_LISTENER, and WAIT_KILLABLE_RECV. The operation and the flags are
/// unsigned ints: only their low 32 bits.
pub fn sys_seccomp(operation: u64, flags: u64, args: u64) -> SyscallResult {
    result(match (operation as u32, flags as u32) {
        (SET_MODE_FILTER, flags) if flags & !(FLAG_TSYNC | FLAG_TSYNC_ESRCH | FLAG_SPEC_ALLOW) == 0 => {
            install(args, flags)
        }
        (GET_ACTION_AVAIL, 0) => copy_from_user(args as *const u32).and_then(|action| {
            if has_action(action) { Ok(0) } else { Err(EOPNOTSUPP as u64) }
        }),
        _ => Err(EINVAL as u64),
    })
}

/// prctl(2) `option` when it is a seccomp request. PR_SET_SECCOMP takes the
/// filter mode only: strict mode is a stub, EINVAL.
pub fn prctl(option: u32, mode: u64, program: u64) -> Option<SyscallResult> {
    Some(result(match (option, mode) {
        (PR_SET_SECCOMP, MODE_FILTER) => install(program, 0),
        (PR_SET_SECCOMP, _) => Err(EINVAL as u64),
        (PR_GET_SECCOMP, _) => {
            Ok(if current_thread_signals().is_some_and(|thread| thread.entry.count() != 0) { MODE_FILTER } else { 0 })
        }
        _ => return None,
    }))
}

fn result(r: Result<u64, u64>) -> SyscallResult {
    match r {
        Ok(v) => SyscallResult::Ok(v),
        Err(e) => SyscallResult::Err(e),
    }
}

/// Install the `struct sock_fprog` at `at` on the calling thread, which has
/// no_new_privs or privilege (EACCES otherwise): without either, a set-user-ID
/// program would run with system calls that fail as its caller chose. Each
/// instruction is read from user memory once, and the copy is what is checked.
/// With FLAG_TSYNC the process's other threads get the caller's filters as well.
fn install(at: u64, flags: u32) -> Result<u64, u64> {
    let program: UserProgram = copy_from_user(at as *const UserProgram)?;
    let len = usize::from(program.len);
    let mut compiler = Compiler::new(len).map_err(|errno| errno as u64)?;
    if !privilege::current_identity()?.no_new_privs {
        privilege::require(Operation::SeccompFilter)?;
    }
    const SIZE: usize = core::mem::size_of::<Insn>();
    let mut chunk = [Insn::default(); 64];
    let mut done = 0;
    while done < len {
        let some = &mut chunk[..(len - done).min(64)];
        let from = program.insns.checked_add((done * SIZE) as u64).ok_or(super::errno::EFAULT as u64)?;
        read_user_bytes(some.as_mut_ptr().cast(), from, some.len() * SIZE)?;
        for &insn in some.iter() {
            compiler.push(insn).map_err(|errno| errno as u64)?;
        }
        done += some.len();
    }
    let program = compiler.finish().map_err(|errno| errno as u64)?;
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let mut guard = crate::process::manager();
    let manager = guard.as_mut().ok_or(ESRCH as u64)?;
    let (pid, row) = manager.find_process_by_thread(tid).ok_or(ESRCH as u64)?;
    let (caller, promised) = (row.signals.thread.clone(), row.cred.no_new_privs);
    let group = (flags & FLAG_TSYNC != 0).then(|| row.thread_group_id.unwrap_or(pid.as_u64()));
    // A new thread is made, and its row inserted, within one hold of
    // PROCESS_MANAGER (`syscall::clone`), and each filter is installed in one.
    // So the threads seen here are all there are, with the filters they have.
    let diverged = group.and_then(|group| {
        manager.group_rows(group).find(|row| row.id != pid && !row.signals.thread.entry.can_follow(&caller.entry))
    });
    if let Some(row) = diverged {
        let number = crate::task::thread::current_pid_ns().number(row.id);
        return if flags & FLAG_TSYNC_ESRCH != 0 { Err(ESRCH as u64) } else { Ok(number) };
    }
    caller.entry.add(program).map_err(|errno| errno as u64)?;
    if let Some(group) = group {
        for row in manager.group_rows_mut(group).filter(|row| row.id != pid) {
            row.signals.thread.entry.follow(&caller.entry);
            // What let the caller install the filter holds for each thread with it.
            row.cred.no_new_privs |= promised;
        }
    }
    Ok(0)
}

/// What system call entry does with a call its thread's filters refused.
#[derive(Clone, Copy)]
pub enum Refusal {
    /// Return this value to user mode. It is the filter's, so a value that
    /// means something inside the kernel (RESTART_CALL) has no effect.
    Return(u64),
    /// Ask the thread's tracer, with this data (`syscall::ptrace`).
    Trace(u32),
    /// End the calling thread with this exit code.
    End(i32),
}

/// Run `thread`'s filters on the system call it is entering. Without a refusal
/// the call runs. For a verdict that ends the process, the other threads are
/// killed here. `thread` is the calling thread, inside kill custody, with
/// interrupts enabled, and `ip` the address after its system call instruction.
pub fn refusal(thread: &ThreadSignals, number: u64, ip: u64, args: [u64; 6]) -> Option<Refusal> {
    let process = match thread.entry.verdict(&data(number, ip, args)) {
        Verdict::Allow => return None,
        Verdict::Errno(errno) => return Some(Refusal::Return(i64::from(errno).wrapping_neg() as u64)),
        Verdict::Trace(data) => return Some(Refusal::Trace(data)),
        Verdict::KillThread => false,
        Verdict::KillProcess => true,
    };
    // The status of a death by SIGSYS, whatever its disposition (seccomp(2)).
    let sigsys = crate::signal::delivery::fault_death_exit_code(SIGSYS);
    let found = crate::task::scheduler::current_thread_id()
        .and_then(|tid| {
            crate::process::with_process_manager(|manager| {
                let (pid, row) = manager.find_process_by_thread(tid)?;
                // A process already ending keeps the status it ends with.
                let code = row.group_end_status.unwrap_or(sigsys);
                // The last thread takes the process with it.
                Some((code, (process || !manager.group_has_other_live_rows(pid)).then_some(pid)))
            })
        })
        .flatten();
    let (code, ending) = found.unwrap_or((sigsys, None));
    if let Some(pid) = ending {
        crate::signal::delivery::terminate_thread_group_peers(pid, code);
    }
    Some(Refusal::End(code))
}

crate::syscall::plain_data::plain_data! {
    UserProgram { len, insns }
}
