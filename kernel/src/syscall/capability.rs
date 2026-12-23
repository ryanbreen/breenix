//! capget(2), capset(2), and prctl(2)'s requests about capabilities and
//! no_new_privs (`process::capability` has the rules and their sources).

use super::errno::{EFAULT, EINVAL, EPERM, ESRCH};
use super::userptr::{copy_from_user, copy_to_user, read_user_bytes, write_user_bytes};
use super::SyscallResult;
use crate::process::capability::{self, Data, Header, Request, Sets};
use crate::process::{Process, ProcessId, ProcessManager};

fn result(r: Result<u64, u64>) -> SyscallResult {
    match r {
        Ok(v) => SyscallResult::Ok(v),
        Err(e) => SyscallResult::Err(e),
    }
}

/// Run `f` with the process manager and the caller's row number.
/// `f` must not copy to or from user memory, which may fault.
fn with_caller<R>(f: impl FnOnce(&mut ProcessManager, ProcessId) -> Result<R, u64>) -> Result<R, u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let mut guard = crate::process::manager();
    let manager = guard.as_mut().ok_or(ESRCH as u64)?;
    let pid = manager.find_process_by_thread(tid).map(|(pid, _)| pid).ok_or(ESRCH as u64)?;
    f(manager, pid)
}

fn sets(row: &Process) -> Sets {
    Sets::of([row.cred.uid, row.cred.euid, row.cred.suid])
}

/// The row that a header's nonzero `pid` names: the process with that ID, or
/// else the thread. Breenix numbers the two apart, so the ID of a
/// process means that process for each caller, also for one whose own thread ID
/// is the same number. A thread's row number is no process ID (getpid gives
/// its leader's).
fn named(manager: &ProcessManager, id: u64) -> Option<(ProcessId, &Process)> {
    let pid = ProcessId::new(id);
    manager
        .get_process(pid)
        .filter(|row| !row.is_non_leader_thread())
        .map(|row| (pid, row))
        .or_else(|| manager.find_process_by_thread(id))
}

/// The call's header, and how many data elements its version passes if it is
/// a known one. An unknown version is overwritten with the preferred one
/// (capget(2)).
fn header(at: u64) -> Result<(Header, Option<usize>), u64> {
    let header: Header = copy_from_user(at as *const Header)?;
    let elements = capability::elements(header.version);
    if elements.is_none() {
        // `version` is the structure's first field.
        copy_to_user(at as *mut u32, &capability::VERSION_3)?;
    }
    Ok((header, elements))
}

/// capget(hdrp, datap): the capability sets of `hdrp->pid` (0 for the caller,
/// and otherwise as `named` finds it). With a null `datap` it reports no sets,
/// and succeeds for an unknown version, so that a program can ask for the
/// preferred one.
pub fn sys_capget(hdrp: u64, datap: u64) -> SyscallResult {
    result((|| {
        let (header, elements) = header(hdrp)?;
        let Some(elements) = elements else {
            return if datap == 0 { Ok(0) } else { Err(EINVAL as u64) };
        };
        if header.pid < 0 {
            return Err(EINVAL as u64);
        }
        let sets = with_caller(|manager, caller| {
            let row = match header.pid {
                0 => manager.get_process(caller),
                id => named(manager, id as u64).map(|(_, row)| row),
            };
            row.map(sets).ok_or(ESRCH as u64)
        })?;
        if datap != 0 {
            let data = sets.to_data();
            write_user_bytes(datap, data.as_ptr() as *const u8, elements * core::mem::size_of::<Data>())?;
        }
        Ok(0)
    })())
}

/// capset(hdrp, datap): succeeds for the sets the caller already has, and
/// does not change them (`capability::check_set`). It acts on the caller alone:
/// `hdrp->pid` is 0, the caller's own thread ID (also where a process has that
/// number), or the caller's process ID. Another target is EPERM.
pub fn sys_capset(hdrp: u64, datap: u64) -> SyscallResult {
    result((|| {
        let (header, elements) = header(hdrp)?;
        let elements = elements.ok_or(EINVAL as u64)?;
        let target = header.pid as i64 as u64;
        if target != 0 && crate::task::scheduler::current_thread_id() != Some(target) {
            with_caller(|manager, caller| match named(manager, target) {
                Some((pid, _)) if pid == caller => Ok(()),
                _ => Err(EPERM as u64),
            })?;
        }
        if datap == 0 {
            return Err(EFAULT as u64);
        }
        let mut data = [Data::default(); 2];
        read_user_bytes(data.as_mut_ptr() as *mut u8, datap, elements * core::mem::size_of::<Data>())?;
        let new = capability::from_data(&data);
        // The sets as they are after the copy: another thread may have changed
        // the process's user IDs during it.
        with_caller(|manager, pid| {
            let now = manager.get_process(pid).map(sets).ok_or(ESRCH as u64)?;
            capability::check_set(now, new).map(|()| 0).map_err(|errno| errno as u64)
        })
    })())
}

/// prctl(2) `option` when it is a request about capabilities or
/// no_new_privs.
pub fn prctl(option: u32, args: [u64; 4]) -> Option<SyscallResult> {
    let request = match capability::request(option, args)? {
        Ok(request) => request,
        Err(errno) => return Some(SyscallResult::Err(errno as u64)),
    };
    Some(result(match request {
        // The caller's own row, not its thread group's: the attribute is the
        // calling thread's (PR_SET_NO_NEW_PRIVS(2const)).
        Request::SetNoNewPrivs => with_caller(|manager, pid| {
            manager.get_process_mut(pid).ok_or(ESRCH as u64)?.cred.no_new_privs = true;
            Ok(0)
        }),
        Request::GetNoNewPrivs => with_caller(|manager, pid| {
            manager.get_process(pid).map(|row| u64::from(row.cred.no_new_privs)).ok_or(ESRCH as u64)
        }),
        Request::Answer(value) => Ok(value),
        Request::Privileged(answer) => with_caller(|manager, pid| {
            let row = manager.get_process(pid).ok_or(ESRCH as u64)?;
            if !row.cred.privileged() {
                return Err(EPERM as u64);
            }
            answer.map_err(|errno| errno as u64)
        }),
    }))
}
