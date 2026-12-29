//! Class a's leaf syscalls (E2.10a, docs/plans/e2-sleepable-contexts.md
//! §4.4 a): getpid, gettid, getppid and uname, which do not wait,
//! whatever their arguments. They run preemptible (`syscall::class`), so
//! this module names no raw spin lock and reads per-CPU state only inside an
//! interrupt-masked section (`tests/syscall_class_structure.rs`).

use super::SyscallResult;

/// sys_getpid - Get the current process ID
pub fn sys_getpid() -> SyscallResult {
    let result = current_pid();
    // The E2.10a kernel test's named point: the result is computed.
    #[cfg(all(target_arch = "aarch64", feature = "boot_tests"))]
    crate::arch_impl::aarch64::user_space_probe::syscall_point(
        crate::arch_impl::aarch64::user_space_probe::SyscallPoint::GetPid,
    );
    result
}

/// The process ID in the running thread's shared CPU account, if it has one. It
/// is immutable, so no process-manager or scheduler serialization is needed.
pub(crate) fn account_pid() -> Option<u64> {
    of_account(|account| account.process_id)
}

/// Whether the calling process is in a user namespace of its own, or was started in one.
pub(crate) fn in_user_ns() -> bool {
    of_account(|account| account.in_user_ns().into()).is_some()
}

fn of_account(read: impl FnOnce(&crate::task::thread::CpuAccount) -> u64) -> Option<u64> {
    crate::arch_without_interrupts(|| {
        #[cfg(target_arch = "x86_64")]
        let ptr = {
            use crate::arch_impl::PerCpuOps;
            crate::arch_impl::x86_64::percpu::X86PerCpu::current_thread_ptr()
        };
        #[cfg(target_arch = "aarch64")]
        let ptr = crate::per_cpu_aarch64::current_thread_ptr();
        let ptr = ptr as *const crate::task::thread::Thread;
        if ptr.is_null() {
            return None;
        }
        // SAFETY: IRQ masking keeps the current thread alive on this CPU;
        // reading its immutable Arc target does not create a mutable alias.
        unsafe {
            (*ptr)
                .cpu_account
                .as_ref()
                .map(|account| read(account))
        }
    })
    .filter(|&id| id != 0)
}

/// The calling thread's process ID (`sys_getpid`).
fn current_pid() -> SyscallResult {
    if let Some(group) = of_account(|account| account.shown_id) {
        return SyscallResult::Ok(group);
    }
    // Disable interrupts when accessing process manager
    crate::arch_without_interrupts(|| {
        // Debug level, as below: a serial line per call serializes the CPUs'
        // getpid on the console.
        log::debug!("sys_getpid called");

        // Get current thread ID from scheduler
        #[cfg(target_arch = "x86_64")]
        let scheduler_thread_id = crate::per_cpu::current_thread_id_lock_free();
        #[cfg(not(target_arch = "x86_64"))]
        let scheduler_thread_id = crate::task::scheduler::current_thread_id();
        log::debug!(
            "sys_getpid: scheduler_thread_id = {:?}",
            scheduler_thread_id
        );

        if let Some(thread_id) = scheduler_thread_id {
            // Find the process that owns this thread
            if let Some(ref manager) = *crate::process::manager() {
                if let Some((_, process)) = manager.find_process_by_thread(thread_id) {
                    // Each thread of a process has its ID: the thread
                    // group's. Debug level: this runs under the process
                    // manager, which the other CPUs wait for while a serial
                    // line is written.
                    let tgid = process.pid_ns.number(process.thread_group());
                    log::debug!(
                        "sys_getpid: Found process {} for thread {}",
                        tgid,
                        thread_id
                    );
                    return SyscallResult::Ok(tgid);
                }
            }

            // If no process found and the id is the no-thread sentinel, there
            // is no caller to name a process for.
            if thread_id == 0 {
                log::info!("sys_getpid: no current thread (id 0 is the no-thread sentinel)");
                return SyscallResult::Ok(0);
            }

            log::warn!("sys_getpid: Thread {} has no associated process", thread_id);
            return SyscallResult::Ok(0); // Return 0 as fallback
        }

        log::error!("sys_getpid: No current thread");
        SyscallResult::Ok(0) // Return 0 as fallback
    }) // End of without_interrupts block
}

/// sys_gettid - Get the current thread ID
pub fn sys_gettid() -> SyscallResult {
    if let Some(number) = crate::task::thread::current_number() {
        return SyscallResult::Ok(number);
    }

    log::error!("sys_gettid: No current thread");
    SyscallResult::Ok(0) // Return 0 as fallback
}

/// sys_getppid - Get the parent process ID
pub fn sys_getppid() -> SyscallResult {
    crate::arch_without_interrupts(|| {
        // Get current thread ID from scheduler
        if let Some(thread_id) = crate::task::scheduler::current_thread_id() {
            // Find the process that owns this thread
            if let Some(ref manager) = *crate::process::manager() {
                if let Some((pid, process)) = manager.find_process_by_thread(thread_id) {
                    // A thread's row records the thread that created it as
                    // its parent; the process's parent is its leader's, and
                    // that parent is the process the forking thread belongs to.
                    let leader = process
                        .thread_group_id
                        .and_then(|tgid| manager.get_process(crate::process::ProcessId::new(tgid)))
                        .filter(|leader| leader.id != pid)
                        .unwrap_or(process);
                    if let Some(parent) = leader.parent {
                        let ppid = manager.thread_group_of(parent).unwrap_or(parent.as_u64());
                        // 0 for a parent in a PID namespace above.
                        return SyscallResult::Ok(process.pid_ns.number(crate::process::ProcessId::new(ppid)));
                    }
                    return SyscallResult::Ok(0); // init has no parent
                }
            }
        }
        SyscallResult::Ok(0) // No process
    })
}

/// Linux utsname structure
#[repr(C)]
#[derive(Clone, Copy)]
struct Utsname {
    sysname: [u8; 65],
    nodename: [u8; 65],
    release: [u8; 65],
    version: [u8; 65],
    machine: [u8; 65],
    domainname: [u8; 65],
}

fn copy_utsname_field(field: &mut [u8; 65], value: &[u8]) {
    let len = core::cmp::min(value.len(), 64);
    field[..len].copy_from_slice(&value[..len]);
}

/// The calling process's execution domain (personality(2)), read from the
/// process table inside an interrupt-masked section as getppid reads it:
/// PER_LINUX for a thread without a process.
pub(super) fn caller_persona() -> u32 {
    crate::arch_without_interrupts(|| {
        let thread_id = crate::task::scheduler::current_thread_id()?;
        let guard = crate::process::manager();
        guard.as_ref()?.find_process_by_thread(thread_id).map(|(_, process)| process.persona)
    })
    .unwrap_or(crate::process::persona::PER_LINUX)
}

/// uname - Get system identification
pub fn sys_uname(buf_ptr: u64) -> SyscallResult {
    if buf_ptr == 0 {
        return SyscallResult::Err(super::errno::EFAULT as u64);
    }

    let mut utsname = Utsname {
        sysname: [0u8; 65],
        nodename: [0u8; 65],
        release: [0u8; 65],
        version: [0u8; 65],
        machine: [0u8; 65],
        domainname: [0u8; 65],
    };

    use crate::fs::procfs::sysctl::{Sys, OSTYPE, RELEASE, VERSION};
    // The release and machine follow the caller's execution domain
    // (personality(2): UNAME26 and PER_LINUX32).
    let persona = caller_persona();
    let mut release = [0u8; 64];
    copy_utsname_field(&mut utsname.sysname, OSTYPE.as_bytes());
    utsname.nodename = Sys::Hostname.name_bytes();
    copy_utsname_field(&mut utsname.release, crate::process::persona::release(persona, RELEASE, &mut release));
    copy_utsname_field(&mut utsname.version, VERSION.as_bytes());
    #[cfg(target_arch = "x86_64")]
    copy_utsname_field(&mut utsname.machine, crate::process::persona::machine(persona, b"x86_64"));
    #[cfg(target_arch = "aarch64")]
    copy_utsname_field(&mut utsname.machine, crate::process::persona::machine(persona, b"aarch64"));
    utsname.domainname = Sys::Domainname.name_bytes();

    if super::userptr::copy_to_user(buf_ptr as *mut Utsname, &utsname).is_err() {
        return SyscallResult::Err(super::errno::EFAULT as u64);
    }
    SyscallResult::Ok(0)
}
