//! Save inherited descriptors before Rust replaces closed ones with /dev/null.
use std::io;
use std::sync::atomic::{AtomicU8, Ordering};

static CLOSED: AtomicU8 = AtomicU8::new(0);

extern "C" fn snapshot() {
    let mut closed = 0;
    for fd in 0..=2 {
        // SAFETY: F_GETFD takes no pointer and accepts an invalid descriptor.
        if unsafe { super::fcntl(fd, libbreenix::io::fcntl_cmd::F_GETFD, 0_u64) } < 0 {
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

// ELF executable preinitializers and Mach-O module initializers also run
// before C main. Neither path needs allocation or any Rust stdio handle.
#[cfg(not(target_os = "breenix"))]
#[used]
#[cfg_attr(target_vendor = "apple", link_section = "__DATA,__mod_init_func")]
#[cfg_attr(not(target_vendor = "apple"), link_section = ".preinit_array")]
static SNAPSHOT: extern "C" fn() = snapshot;

fn ready(fd: u8) -> io::Result<()> {
    if CLOSED.load(Ordering::Relaxed) & (1 << fd) != 0 {
        return Err(io::Error::from_raw_os_error(
            libbreenix::errno::Errno::EBADF as i32,
        ));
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
