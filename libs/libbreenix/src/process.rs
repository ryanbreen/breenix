//! Process management syscall wrappers
//!
//! This module provides both POSIX-named syscall wrappers (fork, getpid, waitpid, exec, etc.)
//! and Rust-idiomatic convenience functions (yield_now). Both layers coexist for flexibility.

use crate::error::Error;
use crate::Errno;
use crate::syscall::{nr, raw};
use crate::types::{Fd, OwnedFd, Pid, Tid};
use core::sync::atomic::{AtomicU8, Ordering};

/// prctl(2)'s child subreaper, with its published numbers.
pub const PR_SET_CHILD_SUBREAPER: i32 = 36;
pub const PR_GET_CHILD_SUBREAPER: i32 = 37;

/// prctl(2)'s signal for the end of the parent, with its published numbers.
pub const PR_SET_PDEATHSIG: i32 = 1;
pub const PR_GET_PDEATHSIG: i32 = 2;

/// prctl(2)'s name of the calling thread, with its published numbers.
pub const PR_SET_NAME: i32 = 15;
pub const PR_GET_NAME: i32 = 16;

/// prctl(2)'s requests about capabilities and no_new_privs
/// (`docs/users/capabilities.md`), with their published numbers (rust-lang
/// libc crate), also in sys/prctl.h.
pub const PR_GET_KEEPCAPS: i32 = 7;
pub const PR_SET_KEEPCAPS: i32 = 8;
pub const PR_CAPBSET_READ: i32 = 23;
pub const PR_CAPBSET_DROP: i32 = 24;
pub const PR_GET_SECUREBITS: i32 = 27;
pub const PR_SET_SECUREBITS: i32 = 28;
pub const PR_SET_NO_NEW_PRIVS: i32 = 38;
pub const PR_GET_NO_NEW_PRIVS: i32 = 39;
pub const PR_CAP_AMBIENT: i32 = 47;
/// prctl(2)'s seccomp requests (`docs/users/seccomp.md`), as above.
pub const PR_GET_SECCOMP: i32 = 21;
pub const PR_SET_SECCOMP: i32 = 22;

/// prctl's PR_SET_CHILD_SUBREAPER or PR_GET_CHILD_SUBREAPER, and the kernel's
/// answer. A kernel from before 2026-12-29 has numbers of its own for the two,
/// and answers ENOSYS to these.
///
/// # Safety
/// `arg` is what `request` takes: for PR_GET_CHILD_SUBREAPER, where an int goes.
pub unsafe fn child_subreaper(request: i32, arg: u64) -> i64 {
    let result = raw::syscall2(nr::PRCTL, request as u64, arg) as i64;
    if result != -(Errno::ENOSYS as i64) {
        return result;
    }
    let own = if request == PR_SET_CHILD_SUBREAPER { 0x4252_0007 } else { 0x4252_0008 };
    raw::syscall2(nr::PRCTL, own, arg) as i64
}

/// Adopt orphaned descendants at this process instead of the next subreaper
/// ancestor or init. Not inherited by fork; kept across exec.
pub fn set_child_subreaper(enabled: bool) -> Result<(), Error> {
    let ret = unsafe { child_subreaper(PR_SET_CHILD_SUBREAPER, u64::from(enabled)) };
    Error::from_syscall(ret)?;
    Ok(())
}

/// Whether this process adopts orphaned descendants as a child subreaper.
pub fn get_child_subreaper() -> Result<bool, Error> {
    let mut value = 0i32;
    let ret = unsafe { child_subreaper(PR_GET_CHILD_SUBREAPER, &mut value as *mut i32 as u64) };
    Error::from_syscall(ret)?;
    Ok(value != 0)
}

/// Breenix's login-session tag (`docs/users/login.md`): request IDs of its
/// own, in the namespace "BR" (0x4252).
pub const PR_SET_LOGIN_TAG: u64 = 0x4252_000b;
pub const PR_GET_LOGIN_TAG: u64 = 0x4252_000c;
pub const PR_KILL_LOGIN_TAG: u64 = 0x4252_000d;

/// Give this process login-session tag `tag` (0 for no tag), which each process it
/// starts inherits. Root only (EPERM).
pub fn set_login_tag(tag: u64) -> Result<(), Error> {
    let ret = unsafe { raw::syscall2(nr::PRCTL, PR_SET_LOGIN_TAG, tag) };
    Error::from_syscall(ret as i64)?;
    Ok(())
}

/// This process's login-session tag, 0 without one.
pub fn login_tag() -> Result<u64, Error> {
    let mut tag = 0u64;
    let ret = unsafe { raw::syscall2(nr::PRCTL, PR_GET_LOGIN_TAG, &mut tag as *mut u64 as u64) };
    Error::from_syscall(ret as i64)?;
    Ok(tag)
}

/// Send `sig` to each process holding login-session tag `tag`, as kill(2)
/// sends it; signal 0 asks only whether one exists. Root only (EPERM); ESRCH
/// when no process holds the tag; EINVAL for tag 0 or an invalid signal.
pub fn kill_login_tag(tag: u64, sig: i32) -> Result<(), Error> {
    let ret = unsafe { raw::syscall3(nr::PRCTL, PR_KILL_LOGIN_TAG, tag, sig as u64) };
    Error::from_syscall(ret as i64)?;
    Ok(())
}

/// pidfd_open(2): a descriptor that polls readable once process `pid` has ended.
pub fn pidfd_open(pid: Pid) -> Result<OwnedFd, Error> {
    let ret = unsafe { raw::syscall2(nr::PIDFD_OPEN, pid.raw(), 0) };
    Error::from_syscall(ret as i64).map(|fd| OwnedFd::new(Fd::from_raw(fd)))
}

/// pidfd_send_signal(2): send `sig` to the process that `process` names, as kill(2) sends it. ESRCH once it
/// has been reaped, whoever has its number now.
pub fn pidfd_send_signal(process: &OwnedFd, sig: i32) -> Result<(), Error> {
    let ret = unsafe { raw::syscall4(nr::PIDFD_SEND_SIGNAL, process.fd().raw(), sig as u64, 0, 0) };
    Error::from_syscall(ret as i64).map(|_| ())
}

/// Result of a fork() call.
pub enum ForkResult {
    /// We are the parent; contains the child's PID.
    Parent(Pid),
    /// We are the child.
    Child,
}

/// Exit the current process with the given exit code.
///
/// This function never returns.
#[inline]
pub fn exit(code: i32) -> ! {
    unsafe {
        raw::syscall1(nr::EXIT, code as u64);
    }
    // Should never reach here, but need this for the ! return type
    loop {
        core::hint::spin_loop();
    }
}

// In a fork child: the ID of the thread that called fork(), read in the
// parent before the fork. 0 when the child hook has no recorded ID to take.
static FORKED_BY: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The calling thread's ID, which the kernel installs in TPIDRRO_EL0
/// (docs/abi/kernel-user-abi.md).
#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn thread_id() -> u64 {
    let id: u64;
    // SAFETY: reads a system register EL0 may read; no memory is accessed.
    unsafe {
        core::arch::asm!("mrs {}, tpidrro_el0", out(reg) id, options(nomem, nostack, preserves_flags));
    }
    id
}

#[cfg(target_arch = "x86_64")]
fn thread_id() -> u64 {
    unsafe { raw::syscall0(nr::GETTID) }
}

/// For libc's fork child hook: the thread ID the surviving thread had in the
/// parent, recorded by `fork()`, or 0 when it recorded no ID. Taking it clears
/// it, so a later caller cannot read an earlier fork's value.
pub fn take_fork_parent_thread_id() -> u64 {
    FORKED_BY.swap(0, core::sync::atomic::Ordering::Relaxed)
}

/// Create a child process (fork).
///
/// Returns:
/// - `Ok(ForkResult::Parent(child_pid))` in the parent
/// - `Ok(ForkResult::Child)` in the child
/// - `Err(Error)` on failure
#[inline]
pub fn fork() -> Result<ForkResult, Error> {
    let forked_by = thread_id();
    let ret = unsafe {
        #[cfg(target_arch = "x86_64")]
        { raw::syscall0(nr::FORK) }
        // ARM64 Linux has no fork syscall; use clone(SIGCHLD, 0, 0, 0, 0)
        #[cfg(target_arch = "aarch64")]
        { raw::syscall5(nr::CLONE, 17, 0, 0, 0, 0) } // 17 = SIGCHLD
    };
    let val = Error::from_syscall(ret as i64)?;
    if val == 0 {
        // The child has one thread, so only this one writes the value here.
        FORKED_BY.store(forked_by, core::sync::atomic::Ordering::Relaxed);
        #[cfg(feature = "std")]
        unsafe {
            extern "C" { fn __breenix_after_fork(); }
            __breenix_after_fork();
        }
        Ok(ForkResult::Child)
    } else {
        Ok(ForkResult::Parent(Pid::from_raw(val)))
    }
}

/// clone3(2)'s struct clone_args.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CloneArgs {
    pub flags: u64,
    pub pidfd: u64,
    pub child_tid: u64,
    pub parent_tid: u64,
    pub exit_signal: u64,
    /// The lowest address of the child's stack.
    pub stack: u64,
    pub stack_size: u64,
    pub tls: u64,
    pub set_tid: u64,
    pub set_tid_size: u64,
    pub cgroup: u64,
}

/// clone3(2) for a child on the caller's memory (CLONE_VM), a thread or a
/// process, that runs `entry(arg)` on the stack that `args` gives, and the
/// kernel's answer: the child's thread ID, or an errno below 0.
///
/// A kernel without clone3, and a seccomp filter that knows only clone, answer
/// ENOSYS. The child is then made with clone(2), if that has what `args` asks.
///
/// # Safety
/// The stack is the child's alone, and ends 16-byte aligned. `entry` never
/// returns. The addresses in `args` are valid for what its flags do with them.
pub unsafe fn clone_onto(args: &CloneArgs, entry: extern "C" fn(u64) -> !, arg: u64) -> i64 {
    const ENOSYS: i64 = -(Errno::ENOSYS as i64);
    let size = core::mem::size_of::<CloneArgs>() as u64;
    let result = start(nr::CLONE3, [args as *const CloneArgs as u64, size, 0, 0, 0], entry, arg);
    if result != ENOSYS {
        return result;
    }
    let top = args.stack + args.stack_size;
    let flags = args.flags | args.exit_signal;
    match clone_order() {
        AS_PUBLISHED => {}
        // This is here only until every machine of ours has a kernel with AT_BREENIX_CLONE; then `clone_order` goes too.
        TAKES_A_FUNCTION => {
            #[cfg(target_arch = "x86_64")]
            let top = {
                let top = top - 8;
                *(top as *mut u64) = 0;
                top
            };
            return raw::syscall6(nr::CLONE, flags, top, entry as *const () as u64, arg, args.child_tid, args.tls) as i64;
        }
        _ => return ENOSYS,
    }
    // clone(2) has 32 bits of flags, one address for the parent's number and
    // the pidfd, and no set_tid.
    let pidfd = args.flags & CLONE_PIDFD != 0;
    if args.flags >> 32 != 0 || args.set_tid_size != 0 || pidfd && args.flags & CLONE_PARENT_SETTID != 0 {
        return ENOSYS;
    }
    let parent_tid = if pidfd { args.pidfd } else { args.parent_tid };
    #[cfg(target_arch = "aarch64")]
    let last = [args.tls, args.child_tid];
    #[cfg(target_arch = "x86_64")]
    let last = [args.child_tid, args.tls];
    start(nr::CLONE, [flags, top, parent_tid, last[0], last[1]], entry, arg)
}

const CLONE_PIDFD: u64 = 0x1000;
const CLONE_PARENT_SETTID: u64 = 0x10_0000;

/// How this kernel's clone(2) reads its arguments: 0 until something has read
/// the auxiliary vector, `AS_PUBLISHED`, or `TAKES_A_FUNCTION`, which is that of
/// a kernel from before AT_BREENIX_CLONE: the function and its argument come
/// third and fourth, and the child starts in the function. No call can tell the
/// two apart, because a seccomp filter or a tracer can answer any call.
static CLONE_ORDER: AtomicU8 = AtomicU8::new(0);
const AS_PUBLISHED: u8 = 1;
const TAKES_A_FUNCTION: u8 = 2;

/// Learn how clone(2) reads its arguments, during process startup.
///
/// # Safety
/// `auxv` must point to the kernel-supplied, AT_NULL-terminated vector.
pub unsafe fn init_clone_from_auxv(mut auxv: *const usize) {
    let mut order = TAKES_A_FUNCTION;
    // SAFETY: the vector is pairs up to AT_NULL.
    unsafe {
        while auxv.read() != 0 {
            if auxv.read() as u64 == crate::auxv::AT_BREENIX_CLONE {
                order = AS_PUBLISHED;
            }
            auxv = auxv.add(2);
        }
    }
    CLONE_ORDER.store(order, Ordering::Relaxed);
}

fn clone_order() -> u8 {
    let order = CLONE_ORDER.load(Ordering::Relaxed);
    // A program and its C library can have a copy of this crate each, and
    // startup tells the library's.
    #[cfg(all(feature = "std", target_os = "breenix"))]
    if order == 0 {
        extern "C" {
            fn getauxval(kind: u64) -> u64;
        }
        const AT_PAGESZ: u64 = 6;
        // SAFETY: getauxval only reads the vector that the C library keeps.
        let (order, vector) = unsafe { (getauxval(crate::auxv::AT_BREENIX_CLONE), getauxval(AT_PAGESZ)) };
        let order = match (order, vector) {
            (0, 0) => 0,
            (0, _) => TAKES_A_FUNCTION,
            _ => AS_PUBLISHED,
        };
        CLONE_ORDER.store(order, Ordering::Relaxed);
        return order;
    }
    order
}

/// Make system call `number`, clone3 or clone, whose child runs `entry(arg)`.
///
/// # Safety
/// As `clone_onto`.
unsafe fn start(number: u64, a: [u64; 5], entry: extern "C" fn(u64) -> !, arg: u64) -> i64 {
    let result: i64;
    // The child goes on here with the caller's registers and 0 as the result,
    // and must not touch the caller's frame. A frame pointer and a return
    // address of 0 end its backtraces.
    #[cfg(target_arch = "aarch64")]
    core::arch::asm!(
        "svc #0", "cbnz x0, 2f", "mov x29, xzr", "mov x30, xzr", "mov x0, x6", "br x5", "2:",
        in("x8") number, inlateout("x0") a[0] => result, in("x1") a[1], in("x2") a[2], in("x3") a[3],
        in("x4") a[4], in("x5") entry, in("x6") arg, options(nostack),
    );
    // As if called: the AMD64 ABI wants RSP+8 16-byte aligned at a function's
    // entry, below the return address.
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!(
        "syscall", "test rax, rax", "jnz 2f", "xor ebp, ebp", "push 0", "mov rdi, r9", "jmp r12", "2:",
        inlateout("rax") number => result, in("rdi") a[0], in("rsi") a[1], in("rdx") a[2], in("r10") a[3],
        in("r8") a[4], in("r12") entry, in("r9") arg, lateout("rcx") _, lateout("r11") _, options(nostack),
    );
    result
}

/// `path` as the kernel takes it. The kernel reads up to the closing NUL, so a path
/// without one is refused (EINVAL) before the kernel could read past the slice.
#[inline]
fn c_path(path: &[u8]) -> Result<u64, Error> {
    if path.last() == Some(&0) {
        Ok(path.as_ptr() as u64)
    } else {
        Err(crate::errno::Errno::EINVAL.into())
    }
}

/// Replace the current process image with a new program (no arguments).
///
/// Note: Currently only supports embedded binaries, not filesystem loading.
/// IMPORTANT: path must be a null-terminated C string slice (ending with \0)
///
/// # Arguments
/// * `path` - Path to the program (must end with \0 byte). Use b"program_name\0"
///
/// # Returns
/// This function should not return on success. On error, returns `Err(Error)`.
///
/// A path without its closing NUL is refused with EINVAL. Rust &str is NOT null-terminated.
/// Use: `exec(b"program_name\0")` instead of `exec("program_name")`
#[inline]
pub fn exec(path: &[u8]) -> Result<core::convert::Infallible, Error> {
    let path = c_path(path)?;
    // Pass null argv - kernel will use program name as argv[0]
    let ret = unsafe {
        raw::syscall3(nr::EXEC, path, 0, inherited_environment() as u64)
    };
    // exec only returns on error
    Err(Error::from_syscall(ret as i64).unwrap_err())
}

/// Replace the current process image with a new program (with arguments).
///
/// This implements execv() which allows passing command-line arguments.
/// The kernel sets up argc/argv on the new process's stack following Linux ABI.
///
/// IMPORTANT: path and each argv element must be null-terminated.
///
/// # Arguments
/// * `path` - Path to the program (must end with \0 byte)
/// * `argv` - Array of argument pointers, must end with a null pointer
///
/// # Example
/// This example replaces the process using the Breenix syscall ABI, so it is compile-checked only.
///
/// ```no_run
/// use libbreenix::process::execv;
///
/// // Execute "cat" with argument "/hello.txt"
/// let path = b"cat\0";
/// let arg0 = b"cat\0";
/// let arg1 = b"/hello.txt\0";
/// let argv: [*const u8; 3] = [arg0.as_ptr(), arg1.as_ptr(), core::ptr::null()];
/// execv(path, argv.as_ptr()).unwrap();
/// ```
///
/// # Returns
/// This function should not return on success. On error, returns `Err(Error)`.
#[inline]
pub fn execv(path: &[u8], argv: *const *const u8) -> Result<core::convert::Infallible, Error> {
    let path = c_path(path)?;
    let ret = unsafe {
        raw::syscall3(nr::EXEC, path, argv as u64, inherited_environment() as u64)
    };
    // exec only returns on error
    Err(Error::from_syscall(ret as i64).unwrap_err())
}

/// Replace the image with explicit arguments and environment. Both arrays must
/// end with a null pointer and their strings must be NUL-terminated.
#[inline]
pub fn execve(path: &[u8], argv: *const *const u8, envp: *const *const u8) -> Result<core::convert::Infallible, Error> {
    let path = c_path(path)?;
    let ret = unsafe { raw::syscall3(nr::EXEC, path, argv as u64, envp as u64) };
    Err(Error::from_syscall(ret as i64).unwrap_err())
}

fn inherited_environment() -> *const *const u8 {
    #[cfg(feature = "std")]
    {
        extern "C" { static environ: *const *const u8; }
        // SAFETY: libc owns the process environment, as for its execv wrapper.
        unsafe { environ }
    }
    #[cfg(not(feature = "std"))]
    { core::ptr::null() }
}

/// Spawn a new process from an ELF binary path (no fork).
///
/// Creates a child process directly without fork+exec, avoiding
/// MAP_SHARED page table duplication issues. The child inherits the
/// parent's process group, session, cwd, and environment.
///
/// # Arguments
/// * `path` - Null-terminated path to the ELF binary (e.g., b"/bin/blauncher\0")
///
/// # Returns
/// `Ok(child_pid)` on success, `Err(Error)` on failure.
#[inline]
pub fn spawn(path: &[u8]) -> Result<Pid, Error> {
    let path = c_path(path)?;
    let ret = unsafe {
        raw::syscall3(nr::SPAWN, path, 0, inherited_environment() as u64)
    };
    Error::from_syscall(ret as i64).map(Pid::from_raw)
}

/// Spawn a new process with arguments (no fork).
///
/// Like `spawn` but allows passing command-line arguments.
///
/// # Arguments
/// * `path` - Null-terminated path to the ELF binary
/// * `argv` - Null-terminated array of string pointers
#[inline]
pub fn spawnv(path: &[u8], argv: *const *const u8) -> Result<Pid, Error> {
    let path = c_path(path)?;
    let ret = unsafe {
        raw::syscall3(nr::SPAWN, path, argv as u64, inherited_environment() as u64)
    };
    Error::from_syscall(ret as i64).map(Pid::from_raw)
}

/// Get the current process ID.
#[inline]
pub fn getpid() -> Result<Pid, Error> {
    let ret = unsafe { raw::syscall0(nr::GETPID) };
    Error::from_syscall(ret as i64).map(Pid::from_raw)
}

/// Get the current thread ID.
#[inline]
pub fn gettid() -> Result<Tid, Error> {
    let ret = unsafe { raw::syscall0(nr::GETTID) };
    Error::from_syscall(ret as i64).map(Tid::from_raw)
}

/// Yield the CPU to the scheduler.
///
/// This is a hint to the scheduler that the current thread is willing
/// to give up its time slice. The scheduler may or may not honor this.
#[inline]
pub fn yield_now() -> Result<(), Error> {
    let ret = unsafe { raw::syscall0(nr::YIELD) };
    Error::from_syscall(ret as i64).map(|_| ())
}

/// waitpid options
pub const WNOHANG: i32 = 1;
#[allow(dead_code)]
pub const WUNTRACED: i32 = 2;

/// Wait for a child process to change state.
///
/// # Arguments
/// * `pid` - Process ID to wait for:
///   - `pid > 0`: Wait for specific child
///   - `pid == -1`: Wait for any child
///   - `pid == 0`: Wait for any child in same process group (not implemented)
///   - `pid < -1`: Wait for any child in process group |pid| (not implemented)
/// * `status` - Pointer to store exit status (can be null)
/// * `options` - Options flags (e.g., WNOHANG)
///
/// # Returns
/// * On success: PID of the terminated child (or 0 if WNOHANG and no child terminated)
/// * On error: `Err(Error)`
#[inline]
pub fn waitpid(pid: i32, status: *mut i32, options: i32) -> Result<Pid, Error> {
    let ret = unsafe {
        raw::syscall4(nr::WAIT4, pid as u64, status as u64, options as u64, 0)
    };
    Error::from_syscall(ret as i64).map(Pid::from_raw)
}

/// Macros for extracting information from waitpid status
///
/// Check if child exited normally (via exit() or return from main)
#[inline]
pub fn wifexited(status: i32) -> bool {
    // In Linux, normal exit is when low 7 bits are 0
    (status & 0x7f) == 0
}

/// Get exit code from status (only valid if WIFEXITED is true)
#[inline]
pub fn wexitstatus(status: i32) -> i32 {
    (status >> 8) & 0xff
}

/// Check if child was terminated by a signal
#[inline]
pub fn wifsignaled(status: i32) -> bool {
    // Signaled if low 7 bits are non-zero and not 0x7f (stopped)
    let sig = status & 0x7f;
    sig != 0 && sig != 0x7f
}

/// Get signal number that terminated the child (only valid if WIFSIGNALED is true)
#[inline]
pub fn wtermsig(status: i32) -> i32 {
    status & 0x7f
}

/// Check if child was stopped by a signal (job control)
#[inline]
pub fn wifstopped(status: i32) -> bool {
    // Stopped if low 8 bits are 0x7f
    (status & 0xff) == 0x7f
}

/// Get signal number that stopped the child (only valid if WIFSTOPPED is true)
#[inline]
pub fn wstopsig(status: i32) -> i32 {
    (status >> 8) & 0xff
}

/// Set the process group ID for a process.
///
/// # Arguments
/// * `pid` - Process ID to set the group for:
///   - `pid == 0`: Use the current process's PID
///   - `pid > 0`: Set the group for the specified process
/// * `pgid` - New process group ID:
///   - `pgid == 0`: Use the PID of the target process as the new PGID
///   - `pgid > 0`: Use the specified PGID
///
/// # Returns
/// * `Ok(())` on success
/// * `Err(Error)` on error
#[inline]
pub fn setpgid(pid: i32, pgid: i32) -> Result<(), Error> {
    let ret = unsafe { raw::syscall2(nr::SETPGID, pid as u64, pgid as u64) };
    Error::from_syscall(ret as i64).map(|_| ())
}

/// Get the process group ID for a process.
///
/// # Arguments
/// * `pid` - Process ID to query:
///   - `pid == 0`: Get the PGID of the current process
///   - `pid > 0`: Get the PGID of the specified process
///
/// # Returns
/// * On success: the process group ID
/// * On error: `Err(Error)`
#[inline]
pub fn getpgid(pid: i32) -> Result<Pid, Error> {
    let ret = unsafe { raw::syscall1(nr::GETPGID, pid as u64) };
    Error::from_syscall(ret as i64).map(Pid::from_raw)
}

/// Set the calling process as a new process group leader.
///
/// This is equivalent to `setpgid(0, 0)`, which sets the current process's
/// PGID to its own PID, making it a process group leader.
///
/// # Returns
/// * `Ok(())` on success
/// * `Err(Error)` on error
#[inline]
pub fn setpgrp() -> Result<(), Error> {
    setpgid(0, 0)
}

/// Get the process group ID of the calling process.
///
/// This is equivalent to `getpgid(0)`.
///
/// # Returns
/// * On success: the process group ID
/// * On error: `Err(Error)`
#[inline]
pub fn getpgrp() -> Result<Pid, Error> {
    getpgid(0)
}

/// Create a new session and set the calling process as the session leader.
///
/// The calling process becomes:
/// - The session leader of a new session
/// - The process group leader of a new process group
/// - Detached from any controlling terminal
///
/// # Returns
/// * On success: the new session ID (which equals the calling process's PID)
/// * On error: `Err(Error)` (typically EPERM if already a process group leader)
#[inline]
pub fn setsid() -> Result<Pid, Error> {
    let ret = unsafe { raw::syscall0(nr::SETSID) };
    Error::from_syscall(ret as i64).map(Pid::from_raw)
}

/// Get the session ID of a process.
///
/// # Arguments
/// * `pid` - Process ID to query:
///   - `pid == 0`: Get the SID of the current process
///   - `pid > 0`: Get the SID of the specified process
///
/// # Returns
/// * On success: the session ID
/// * On error: `Err(Error)` (typically ESRCH if process not found)
#[inline]
pub fn getsid(pid: i32) -> Result<Pid, Error> {
    let ret = unsafe { raw::syscall1(nr::GETSID, pid as u64) };
    Error::from_syscall(ret as i64).map(Pid::from_raw)
}

/// Get the current working directory.
///
/// Writes the absolute pathname of the current working directory
/// to the provided buffer.
///
/// # Arguments
/// * `buf` - Buffer to store the path
///
/// # Returns
/// * On success: number of bytes written, the terminating NUL included
/// * On error: `Err(Error)`
///
/// # Errors
/// * EFAULT - Invalid buffer pointer
/// * ERANGE - Buffer too small
#[inline]
pub fn getcwd(buf: &mut [u8]) -> Result<usize, Error> {
    let ret = unsafe {
        raw::syscall2(nr::GETCWD, buf.as_mut_ptr() as u64, buf.len() as u64)
    };
    Error::from_syscall(ret as i64).map(|v| v as usize)
}

/// Change the current working directory.
///
/// Changes the current working directory to the specified path.
///
/// # Arguments
/// * `path` - Path to the new working directory (must be null-terminated)
///
/// # Returns
/// * `Ok(())` on success
/// * `Err(Error)` on error
///
/// # Errors
/// * ENOENT - Directory does not exist
/// * ENOTDIR - Path is not a directory
/// * EACCES - Permission denied
#[inline]
pub fn chdir(path: &[u8]) -> Result<(), Error> {
    let ret = unsafe { raw::syscall1(nr::CHDIR, c_path(path)?) };
    Error::from_syscall(ret as i64).map(|_| ())
}

/// Changes the current working directory to the directory open as `fd`.
///
/// # Errors
/// * EBADF - `fd` is not an open file descriptor
/// * ENOTDIR - `fd` does not refer to a directory
/// * EACCES - Search permission is denied on the directory
#[inline]
pub fn fchdir(fd: Fd) -> Result<(), Error> {
    let ret = unsafe { raw::syscall1(nr::FCHDIR, fd.raw()) };
    Error::from_syscall(ret as i64).map(|_| ())
}

/// prctl(2)'s requests about who may look into the process, with their
/// published numbers.
pub const PR_GET_DUMPABLE: i32 = 3;
pub const PR_SET_DUMPABLE: i32 = 4;

#[cfg(test)]
mod tests {
    use super::chdir;
    use crate::{errno::Errno, error::Error};

    #[test]
    fn a_path_without_its_nul_is_refused() {
        assert!(matches!(chdir(b"/"), Err(Error::Os(Errno::EINVAL))));
        assert!(matches!(chdir(b""), Err(Error::Os(Errno::EINVAL))));
        assert!(chdir(b"/\0").is_ok());
    }
}
