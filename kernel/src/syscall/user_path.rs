//! Copying a NUL-terminated pathname in from user memory
//! (`userptr::copy_path_bytes_from_user`).
//!
//! The rules (POSIX pathname arguments; the errors the Linux man pages give
//! for them): the pathname is the bytes before the first NUL. EFAULT when a
//! byte up to and including that NUL lies outside the process's legitimate
//! user ranges or cannot be read; ENAMETOOLONG when the first `max` bytes hold
//! no NUL; ENOMEM when the kernel buffer cannot grow. No byte after the NUL's
//! page is read.
//!
//! The copy reads page-bounded runs of up to `RUN` bytes, not one byte per
//! read: one user copy for a pathname inside one page, two across a page
//! boundary (phase 3 gap plan section 20, fix 1).
//!
//! The source is a trait so a host test can drive the same code over a model of
//! user memory and count its reads (`tests/user_path_copy.rs`).

use alloc::vec::Vec;

pub const EFAULT: u64 = 14;
pub const ENOMEM: u64 = 12;
pub const ENAMETOOLONG: u64 = 36;

/// What the copy reads through: the legitimate-range check and the
/// fault-tolerant copy.
pub trait UserSource {
    /// Whether `[addr, addr + len)` lies in the process's legitimate user ranges.
    fn valid(&self, addr: u64, len: usize) -> bool;
    /// Copy `len` bytes from user `addr` to `dst`; `Err(EFAULT)` if any of them
    /// cannot be read.
    ///
    /// # Safety
    /// `dst` is a kernel buffer of at least `len` writable bytes.
    unsafe fn read(&mut self, dst: *mut u8, addr: u64, len: usize) -> Result<(), u64>;
}

/// The most one read copies. A pathname's usual length fits in one read; the
/// bytes after its NUL that the read also copies lie in the NUL's own page.
pub const RUN: usize = 256;
const PAGE: u64 = 4096;

/// Copy the pathname at user `ptr`, without its NUL, reading at most `max`
/// bytes.
///
/// Each read stays inside one 4 KiB page. Whether a byte can be read is a
/// property of its page (its translation and permissions) and of the
/// legitimate-range check, so a read of a run inside one page succeeds exactly
/// when its first byte can be read, provided the whole run passes the range
/// check: the result is the one a byte-by-byte copy gives. A run whose tail
/// leaves the legitimate ranges is copied a byte at a time.
pub fn copy_path(source: &mut impl UserSource, ptr: u64, max: usize) -> Result<Vec<u8>, u64> {
    if ptr == 0 || !source.valid(ptr, 1) {
        return Err(EFAULT);
    }
    let mut bytes = Vec::<u8>::new();
    bytes.try_reserve(RUN).map_err(|_| ENOMEM)?;
    let mut offset = 0usize;
    while offset < max {
        let addr = ptr.checked_add(offset as u64).ok_or(EFAULT)?;
        let page_left = (PAGE - (addr & (PAGE - 1))) as usize;
        let run = page_left.min(RUN).min(max - offset);
        bytes.try_reserve(run).map_err(|_| ENOMEM)?;
        let filled = bytes.len();
        let spare = bytes.spare_capacity_mut().as_mut_ptr() as *mut u8;
        if source.valid(addr, run) {
            // SAFETY: `try_reserve(run)` left at least `run` spare bytes.
            unsafe { source.read(spare, addr, run)? };
        } else {
            for i in 0..run {
                let at = addr + i as u64;
                if !source.valid(at, 1) {
                    return Err(EFAULT);
                }
                // SAFETY: byte `i` of the `run` spare bytes.
                unsafe { source.read(spare.add(i), at, 1)? };
                // SAFETY: byte `i` was written just above.
                if unsafe { spare.add(i).read() } == 0 {
                    // SAFETY: bytes `filled..filled + i` are initialized.
                    unsafe { bytes.set_len(filled + i) };
                    return Ok(bytes);
                }
            }
        }
        // SAFETY: the read initialized `run` bytes at `spare`.
        let copied = unsafe { core::slice::from_raw_parts(spare, run) };
        if let Some(nul) = nul_index(copied) {
            // SAFETY: bytes `filled..filled + nul` are initialized.
            unsafe { bytes.set_len(filled + nul) };
            return Ok(bytes);
        }
        // SAFETY: the read initialized the `run` bytes.
        unsafe { bytes.set_len(filled + run) };
        offset += run;
    }
    Err(ENAMETOOLONG)
}

/// The index of the first NUL in `bytes`, testing eight bytes at a time.
///
/// For a word `w`, `(w - 0x01..01) & !w & 0x80..80` has a bit set exactly
/// when some byte of `w` is a NUL: a NUL borrows into its own top bit, and a
/// byte whose top bit is already set is masked out by `!w`. A borrow can also
/// set a top bit above the first NUL, so the word only says a NUL is present;
/// the byte scan of that word finds the first one. claim-lint:ok:
/// tests/user_path_copy.rs checks NULs after bytes 0x01 and 0x80 to 0xff at
/// 8 alignments and 40 lengths.
fn nul_index(bytes: &[u8]) -> Option<usize> {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    let mut words = bytes.chunks_exact(8);
    let mut base = 0usize;
    for word in &mut words {
        let mut eight = [0u8; 8];
        eight.copy_from_slice(word);
        let w = u64::from_ne_bytes(eight);
        if w.wrapping_sub(ONES) & !w & HIGHS != 0 {
            return word.iter().position(|&byte| byte == 0).map(|at| base + at);
        }
        base += 8;
    }
    words.remainder().iter().position(|&byte| byte == 0).map(|at| base + at)
}
