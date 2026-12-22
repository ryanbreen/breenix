//! The execution domain, personality(2): a per-process 32-bit value whose low
//! byte names the domain and whose upper bytes are flags. Each row of a thread
//! group holds the same value; fork, clone, and spawn copy it, and exec keeps
//! it (`process::Process::persona`).
//!
//! Breenix takes only what it can honour, and refuses the rest with the one
//! error personality(2) gives, EINVAL ("The kernel was unable to change the
//! personality"):
//! - PER_LINUX, and PER_LINUX32 on x86-64, where uname(2) then names the 32-bit
//!   machine. personality(2) forbids PER_LINUX32 on 64-bit ARM where 32-bit
//!   programs cannot run, and they cannot on Breenix.
//! - UNAME26, which uname(2) follows.
//! - ADDR_NO_RANDOMIZE: Breenix does not randomize the address space, so the
//!   flag already holds.
//! - SHORT_INODE and WHOLE_SECONDS, which personality(2) says have no effect.
//!
//! READ_IMPLIES_EXEC is refused so that a readable mapping does not become
//! executable (W^X stays). MMAP_PAGE_ZERO, ADDR_COMPAT_LAYOUT,
//! ADDR_LIMIT_32BIT, ADDR_LIMIT_3GB, STICKY_TIMEOUTS, and FDPIC_FUNCPTRS would
//! each change behaviour Breenix does not change, so each is refused rather
//! than stored with no effect.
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
/// No address-space randomization (libc crate `ADDR_NO_RANDOMIZE`).
pub const ADDR_NO_RANDOMIZE: u32 = 0x004_0000;
/// No effect (libc crate `SHORT_INODE`; personality(2)).
pub const SHORT_INODE: u32 = 0x100_0000;
/// No effect (libc crate `WHOLE_SECONDS`; personality(2)).
pub const WHOLE_SECONDS: u32 = 0x200_0000;
/// The persona that asks for the current one without changing it
/// (personality(2)).
pub const QUERY: u32 = 0xffff_ffff;

/// The flags Breenix takes.
const HONOURED: u32 = UNAME26 | ADDR_NO_RANDOMIZE | SHORT_INODE | WHOLE_SECONDS;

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
/// allowed: on x86-64, not on ARM64. Anything else is EINVAL.
pub fn request(persona: u64, domain32: bool) -> Result<Request, i32> {
    let persona = persona as u32;
    if persona == QUERY {
        return Ok(Request::Query);
    }
    let domain_ok = match persona & PER_MASK {
        PER_LINUX => true,
        PER_LINUX32 => domain32,
        _ => false,
    };
    if !domain_ok || persona & !PER_MASK & !HONOURED != 0 {
        return Err(EINVAL);
    }
    Ok(Request::Set(persona))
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
