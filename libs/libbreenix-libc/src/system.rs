//! system (ISO C17 7.22.4.8, POSIX.1-2024 XSH system()), over posix_spawn.

use core::ptr::{null, null_mut};

use crate::pthread::{
    errno, pthread_setcancelstate, pthread_setcanceltype, pthread_testcancel, set_errno, Cleanup, RecursiveLock,
    __breenix_cleanup_pop, __breenix_cleanup_push,
};
use crate::spawn::{
    posix_spawn, posix_spawnattr_init, posix_spawnattr_setflags, posix_spawnattr_setsigdefault,
    posix_spawnattr_setsigmask, Attr, SETSIGDEF, SETSIGMASK,
};

const SHELL: *const u8 = c"/bin/sh".as_ptr().cast();
const EINTR: i32 = 4;
const X_OK: i32 = 1;
const SIGINT: i32 = 2;
const SIGQUIT: i32 = 3;
const SIGKILL: i32 = 9;
const SIGCHLD: i32 = 17;
const SIG_IGN: u64 = 1;
const SIG_BLOCK: i32 = 0;
const SIG_SETMASK: i32 = 2;
// <pthread.h>
const CANCEL_DISABLE: i32 = 1;
const CANCEL_DEFERRED: i32 = 0;

/// `struct sigaction` of <signal.h>.
#[repr(C)]
#[derive(Clone, Copy)]
struct Action {
    handler: u64,
    mask: u64,
    flags: i32,
    restorer: u64,
}

const NONE: Action = Action { handler: 0, mask: 0, flags: 0, restorer: 0 };

/// The two terminal signals are ignored while any thread waits in system: the
/// first to enter keeps the program's own actions, and the last to leave puts
/// them back.
struct Ignored {
    waiting: usize,
    interrupt: Action,
    quit: Action,
}

static LOCK: RecursiveLock = RecursiveLock::new();
static mut IGNORED: Ignored = Ignored { waiting: 0, interrupt: NONE, quit: NONE };

unsafe fn swap(signal: i32, new: &Action, old: *mut Action) {
    crate::sigaction(signal, (new as *const Action).cast(), old.cast());
}

/// Ignore SIGINT and SIGQUIT, and tell which of them the program did not
/// ignore itself: the shell starts with the default action for those.
unsafe fn enter() -> u64 {
    let ignore = Action { handler: SIG_IGN, ..NONE };
    LOCK.lock();
    let ignored = &mut *core::ptr::addr_of_mut!(IGNORED);
    if ignored.waiting == 0 {
        swap(SIGINT, &ignore, &mut ignored.interrupt);
        swap(SIGQUIT, &ignore, &mut ignored.quit);
    }
    ignored.waiting += 1;
    let mut set = 0;
    for (signal, action) in [(SIGINT, ignored.interrupt), (SIGQUIT, ignored.quit)] {
        if action.handler != SIG_IGN {
            set |= 1 << (signal - 1);
        }
    }
    LOCK.unlock();
    set
}

unsafe fn leave() {
    LOCK.lock();
    let ignored = &mut *core::ptr::addr_of_mut!(IGNORED);
    ignored.waiting -= 1;
    if ignored.waiting == 0 {
        swap(SIGINT, &ignored.interrupt, null_mut());
        swap(SIGQUIT, &ignored.quit, null_mut());
    }
    LOCK.unlock();
}

/// Wait for the shell to end, and return its status, or -1.
unsafe fn reap(pid: i32) -> i32 {
    let mut status = 0;
    while crate::waitpid(pid, &mut status, 0) < 0 {
        if errno() != EINTR {
            return -1;
        }
    }
    status
}

/// What a thread that waits in system has to undo.
struct Waiting {
    pid: i32,
    mask: u64,
}

/// The thread is canceled while it waits: end the shell, take its status, and put
/// the signals back. Cancellation is disabled by now.
unsafe extern "C" fn canceled(waiting: *mut u8) {
    let waiting = &*waiting.cast::<Waiting>();
    crate::kill(waiting.pid, SIGKILL);
    reap(waiting.pid);
    restore(waiting.mask);
}

/// Undo what system changed for the time of the command.
unsafe fn restore(mask: u64) {
    crate::sigprocmask(SIG_SETMASK, &mask, null_mut());
    leave();
}

/// Run the command, whose shell has `mask` as its signal mask, and wait for it with
/// the cancellation state `state`.
unsafe fn run(command: *const u8, defaults: u64, mask: u64, state: i32) -> i32 {
    let mut attr = Attr::default();
    posix_spawnattr_init(&mut attr);
    posix_spawnattr_setsigdefault(&mut attr, &defaults);
    posix_spawnattr_setsigmask(&mut attr, &mask);
    posix_spawnattr_setflags(&mut attr, SETSIGDEF | SETSIGMASK);
    let argv = [c"sh".as_ptr().cast(), c"-c".as_ptr().cast(), c"--".as_ptr().cast(), command, null()];
    let mut pid = 0;
    // A shell that cannot be executed ends its process with status 127, as
    // system's page asks.
    let error = posix_spawn(&mut pid, SHELL, null(), &attr, argv.as_ptr(), crate::env::environ.cast());
    if error != 0 {
        set_errno(error);
        return -1;
    }
    let mut waiting = Waiting { pid, mask };
    let mut frame = Cleanup::new();
    __breenix_cleanup_push(&mut frame, canceled, (&mut waiting as *mut Waiting).cast());
    pthread_setcancelstate(state, null_mut());
    let status = reap(pid);
    pthread_setcancelstate(CANCEL_DISABLE, null_mut());
    __breenix_cleanup_pop(&mut frame, 0);
    status
}

#[no_mangle]
pub unsafe extern "C" fn system(command: *const u8) -> i32 {
    if command.is_null() {
        let saved = errno();
        let found = crate::access(SHELL, X_OK) == 0;
        set_errno(saved);
        return i32::from(found);
    }
    // system is a cancellation point: a request is acted on here, while the command
    // runs, or at the end. The wait takes one only where it has not reaped the
    // shell, so the type is deferred, also in a thread that has the other.
    pthread_testcancel();
    let (mut state, mut kind) = (0, 0);
    pthread_setcancelstate(CANCEL_DISABLE, &mut state);
    pthread_setcanceltype(CANCEL_DEFERRED, &mut kind);
    let defaults = enter();
    let child = 1u64 << (SIGCHLD - 1);
    let mut mask = 0;
    crate::sigprocmask(SIG_BLOCK, &child, &mut mask);
    let status = run(command, defaults, mask, state);
    let saved = errno();
    restore(mask);
    pthread_setcanceltype(kind, null_mut());
    pthread_setcancelstate(state, null_mut());
    pthread_testcancel();
    set_errno(saved);
    status
}
