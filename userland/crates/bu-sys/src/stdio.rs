//! Save inherited descriptors and SIGPIPE before Rust initializes std.
use super::{default_sigpipe, flag_word, ignore_sigpipe, signal, FlagWord};
use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicU8, Ordering};

static CLOSED: AtomicU8 = AtomicU8::new(0);

const UNKNOWN: u8 = 0;
const DEFAULT: u8 = 1;
const IGNORED: u8 = 2;
static PIPE_ACTION: AtomicU8 = AtomicU8::new(UNKNOWN);

// POSIX exec preserves ignored signals and resets caught signals to default.
#[cfg(not(target_os = "freebsd"))]
fn pipe_ignored() -> io::Result<bool> {
    let mut action = signal::Sigaction::default();
    signal::sigaction(signal::SIGPIPE, None, Some(&mut action))?;
    Ok(action.handler == signal::SIG_IGN)
}

// FreeBSD's sigaction table is still pending. POSIX signal returns the
// previous disposition. Restore it immediately in the single-threaded caller.
#[cfg(target_os = "freebsd")]
fn pipe_ignored() -> io::Result<bool> {
    let old = super::set_disposition(signal::SIGPIPE, signal::SIG_IGN)?;
    super::set_disposition(signal::SIGPIPE, old)?;
    Ok(old == signal::SIG_IGN)
}

extern "C" fn snapshot() {
    if let Ok(ignored) = pipe_ignored() {
        let action = if ignored { IGNORED } else { DEFAULT };
        PIPE_ACTION.store(action, Ordering::Relaxed);
    }
    let mut closed = 0;
    for fd in 0..=2 {
        if flag_word(fd, FlagWord::GetDescriptor, 0).is_err() {
            closed |= 1 << fd;
        }
    }
    CLOSED.store(closed, Ordering::Relaxed);
}

// The ordinary Breenix linker script has no constructor sections. Supply
// the weak bounds consumed by libbreenix-libc's crt::run_main directly.
// It walks this array before calling the compiler-generated C main, which
// enters Rust's runtime. Both Breenix targets use 64-bit function pointers.
#[cfg(target_os = "breenix")]
core::arch::global_asm!(
    ".pushsection .rodata.bu_stdio,\"a\"",
    ".p2align 3",
    ".globl __breenix_preinit_array_start, __breenix_preinit_array_end",
    "__breenix_preinit_array_start:",
    ".quad {snapshot}",
    "__breenix_preinit_array_end:",
    ".popsection",
    snapshot = sym snapshot,
);

// The static ARM64 musl probe with a callback in each ELF section ran
// only .init_array. Use its early constructor slot before Rust starts.
// tests/posix.rs checks the inherited EBADF across exec.
#[cfg(not(target_os = "breenix"))]
#[used]
#[cfg_attr(target_vendor = "apple", link_section = "__DATA,__mod_init_func")]
#[cfg_attr(target_env = "musl", link_section = ".init_array.00001")]
#[cfg_attr(
    not(any(target_vendor = "apple", target_env = "musl")),
    link_section = ".preinit_array"
)]
static SNAPSHOT: extern "C" fn() = snapshot;

/// Call at command entry, before writing output or applying signal options.
pub fn restore_sigpipe() {
    let result = match PIPE_ACTION.load(Ordering::Relaxed) {
        UNKNOWN => Err(io::Error::other("missing startup snapshot")),
        IGNORED => ignore_sigpipe(),
        _ => default_sigpipe(),
    };
    if let Err(error) = result {
        eprintln!("cannot restore SIGPIPE: {error}");
        std::process::exit(125);
    }
}

/// Capture the action after env or timeout has applied its options. Rust
/// resets SIGPIPE before running the child's pre_exec callbacks.
pub fn preserve_sigpipe(command: &mut Command) -> &mut Command {
    let ignored = pipe_ignored().map_err(|error| error.kind());
    // SAFETY: the callback reads captured scalars and calls only signal(3),
    // which is async-signal-safe, so it cannot meet a lock held at the
    // fork. Std has no safe hook between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if ignored? {
                ignore_sigpipe()
            } else {
                default_sigpipe()
            }
        })
    }
}

fn ready(fd: u8) -> io::Result<()> {
    if CLOSED.load(Ordering::Relaxed) & (1 << fd) != 0 {
        return Err(io::Error::from_raw_os_error(crate::os::EBADF));
    }
    Ok(())
}

pub fn stdin() -> io::Result<io::StdinLock<'static>> {
    ready(0)?;
    Ok(io::stdin().lock())
}

pub fn stdout_ready() -> io::Result<()> {
    ready(1)
}

pub fn stderr() -> io::Result<io::StderrLock<'static>> {
    ready(2)?;
    Ok(io::stderr().lock())
}
