//! The execution domain, personality(2): a per-process 32-bit value whose low
//! byte names the domain and whose upper bytes are flags. Each row of a thread
//! group holds the same value; fork, clone, and spawn copy it, and exec keeps
//! it (`process::Process::persona`).
//!
//! Like a 64-bit Linux, Breenix takes every domain and flag but one:
//! PER_LINUX32 is EINVAL ("The kernel was unable to change the personality")
//! on 64-bit ARM, where 32-bit programs cannot run. On x86-64 it makes
//! uname(2) name the 32-bit machine. What the flags do here:
//! - UNAME26: uname(2) follows it.
//! - ADDR_COMPAT_LAYOUT: the next program's mappings go bottom-up
//!   (`Mapping::start_image`).
//! - READ_IMPLIES_EXEC: a readable mapping, of shared memory too, is
//!   executable, unless its file is on a noexec mount. It holds for the
//!   process that set it and not for others on the same memory, and an exec or
//!   a spawn clears it (`after_exec`).
//! - STICKY_TIMEOUTS: select(2) leaves its timeout as it was.
//! - ADDR_NO_RANDOMIZE holds always, since Breenix does not randomize the
//!   address space.
//! - ADDR_LIMIT_32BIT, ADDR_LIMIT_3GB, and FDPIC_FUNCPTRS change nothing for a
//!   64-bit program, and SHORT_INODE and WHOLE_SECONDS nothing at all.
//! - MMAP_PAGE_ZERO maps nothing: page 0 is below the lowest address that mmap
//!   gives out, as it is below vm.mmap_min_addr for a user of Linux.
//!
//! A program that its file gives a user or group ID starts without the flags that
//! would change where its memory lies (`after_exec`).
//!
//! The answers are those of Debian 13 on 64-bit ARM (Linux 7.0).
//!
//! Sources: the flag values are the rust-lang libc crate's (0.2.192,
//! `linux_like/mod.rs` and `linux/gnu/mod.rs`). The crate lacks the domain
//! numbers and the domain mask, which come from the published ABI header
//! <linux/personality.h> as interface facts.

/// The low byte, which names the execution domain (<linux/personality.h>).
pub const PER_MASK: u32 = 0x00ff;
/// The Linux execution domain (<linux/personality.h>).
pub const PER_LINUX: u32 = 0x0000;
/// The 32-bit Linux execution domain (<linux/personality.h>).
pub const PER_LINUX32: u32 = 0x0008;
/// uname(2) reports a 2.6.(40+x) release (libc crate `UNAME26`).
pub const UNAME26: u32 = 0x002_0000;
/// The persona that asks for the current one without changing it
/// (personality(2)).
pub const QUERY: u32 = 0xffff_ffff;

/// Mappings go bottom-up from the next exec on (libc crate `ADDR_COMPAT_LAYOUT`).
pub const ADDR_COMPAT_LAYOUT: u32 = 0x020_0000;
/// PROT_READ implies PROT_EXEC (libc crate `READ_IMPLIES_EXEC`).
pub const READ_IMPLIES_EXEC: u32 = 0x040_0000;
/// No randomized addresses (libc crate `ADDR_NO_RANDOMIZE`).
const ADDR_NO_RANDOMIZE: u32 = 0x004_0000;
/// A readable page 0 (libc crate `MMAP_PAGE_ZERO`).
const MMAP_PAGE_ZERO: u32 = 0x010_0000;
/// select(2) does not write its timeout (libc crate `STICKY_TIMEOUTS`).
pub const STICKY_TIMEOUTS: u32 = 0x400_0000;

/// The release number UNAME26 reports in front of the minor number:
/// 2.6.(40+x) (personality(2)).
const UNAME26_BASE: u32 = 40;

const EINVAL: i32 = 22;

/// What a personality(2) call asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// 0xffffffff: report the persona and leave it.
    Query,
    /// Set this persona.
    Set(u32),
}

/// The request `persona` makes. The domain is a 32-bit value
/// (personality(2)), so only the low 32 bits are read: a C caller's
/// sign-extended -1 is the query too. `domain32` is whether PER_LINUX32 is
/// allowed: on x86-64, not on ARM64, where it is EINVAL.
pub fn request(persona: u64, domain32: bool) -> Result<Request, i32> {
    let persona = persona as u32;
    if persona == QUERY {
        return Ok(Request::Query);
    }
    if persona & PER_MASK == PER_LINUX32 && !domain32 {
        return Err(EINVAL);
    }
    Ok(Request::Set(persona))
}

/// What a program starts with whose exec or spawn found `persona`. `identified` is
/// whether its file gave it a user or group ID, the caller's own too. Debian 13
/// clears the same flags then, and for a file with capabilities, which Breenix
/// does not have; it keeps them where no_new_privs or a nosuid mount withholds
/// the ID.
pub fn after_exec(persona: u32, identified: bool) -> u32 {
    let cleared = if identified {
        READ_IMPLIES_EXEC | ADDR_COMPAT_LAYOUT | ADDR_NO_RANDOMIZE | MMAP_PAGE_ZERO
    } else {
        READ_IMPLIES_EXEC
    };
    persona & !cleared
}

/// The machine uname(2) reports: the 32-bit one under PER_LINUX32
/// (personality(2): "i686" instead of "x86_64").
pub fn machine(persona: u32, native: &'static [u8]) -> &'static [u8] {
    if persona & PER_MASK == PER_LINUX32 && native == b"x86_64" {
        b"i686"
    } else {
        native
    }
}

/// The release uname(2) reports. Under UNAME26 a release MAJOR.x... reads
/// 2.6.(40+x) followed by whatever followed x; a release without a numeric
/// minor number is reported unchanged. `buf` holds the rewritten text.
pub fn release<'a>(persona: u32, release: &'a str, buf: &'a mut [u8; 64]) -> &'a [u8] {
    if persona & UNAME26 == 0 {
        return release.as_bytes();
    }
    let Some((major, rest)) = release.split_once('.') else {
        return release.as_bytes();
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let minor = rest[..digits].parse::<u32>().ok();
    let (Some(minor), false) = (minor, major.is_empty() || !major.bytes().all(|b| b.is_ascii_digit())) else {
        return release.as_bytes();
    };
    let Some(number) = minor.checked_add(UNAME26_BASE) else {
        return release.as_bytes();
    };
    let mut digits_buf = [0u8; 10];
    let mut n = number;
    let mut at = digits_buf.len();
    loop {
        at -= 1;
        digits_buf[at] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let mut len = 0;
    for &b in b"2.6.".iter().chain(&digits_buf[at..]).chain(rest[digits..].as_bytes()) {
        // uname(2)'s field holds 64 bytes and a NUL.
        if len == buf.len() {
            break;
        }
        buf[len] = b;
        len += 1;
    }
    &buf[..len]
}
