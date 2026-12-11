//! Copying a NUL-terminated pathname in from user memory
//! (`userptr::copy_path_bytes_from_user`).
//!
//! The rules (POSIX pathname arguments; the errors the Linux man pages give
//! for them): the pathname is the bytes before the first NUL. EFAULT when a
//! byte up to and including that NUL lies outside the process's legitimate
//! user ranges or cannot be read; ENAMETOOLONG when the first `max` bytes hold
//! no NUL; ENOMEM when the kernel buffer cannot grow to hold the bytes before
//! the NUL (it grows for no byte at or after it, so a fault or the NUL decides
//! first). No byte after the NUL's page is read.
//!
//! The copy reads page-bounded runs of up to `RUN` bytes, not one byte per
//! read: one user copy for a pathname inside one page, two across a page
//! boundary (phase 3 gap plan section 20, fix 1).
//!
//! The source is a trait so a host test can drive the same code over a model of
//! user memory and count its reads (`tests/user_path_copy.rs`).

use alloc::{borrow::Cow, vec::Vec};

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
    copy_rest(source, ptr, max, bytes)
}

/// Borrow the caller's scratch buffer when the first read contains the
/// entire pathname. Longer or page-crossing names continue in a vector.
pub fn copy_path_inline<'a>(
    source: &mut impl UserSource,
    ptr: u64,
    max: usize,
    inline: &'a mut [u8; RUN],
) -> Result<Cow<'a, [u8]>, u64> {
    if ptr == 0 || !source.valid(ptr, 1) {
        return Err(EFAULT);
    }
    if max == 0 {
        return Err(ENAMETOOLONG);
    }
    let run = run_len(ptr, max);
    // SAFETY: run_len limits the write to RUN bytes in inline.
    let got = unsafe { read_run(source, inline.as_mut_ptr(), ptr, run)? };
    if let Some(nul) = nul_index(&inline[..got]) {
        return Ok(Cow::Borrowed(&inline[..nul]));
    }
    if got == max {
        return Err(ENAMETOOLONG);
    }
    let mut bytes = Vec::new();
    bytes.try_reserve(RUN).map_err(|_| ENOMEM)?;
    // SAFETY: the reservation left RUN spare bytes and read_run initialized
    // got <= RUN bytes in the distinct caller buffer.
    unsafe {
        core::ptr::copy_nonoverlapping(
            inline.as_ptr(),
            bytes.spare_capacity_mut().as_mut_ptr().cast::<u8>(),
            got,
        );
        bytes.set_len(got);
    }
    copy_rest(source, ptr, max, bytes).map(Cow::Owned)
}

fn run_len(addr: u64, left: usize) -> usize {
    let page_left = (PAGE - (addr & (PAGE - 1))) as usize;
    page_left.min(RUN).min(left)
}

fn copy_rest(
    source: &mut impl UserSource,
    ptr: u64,
    max: usize,
    mut bytes: Vec<u8>,
) -> Result<Vec<u8>, u64> {
    // A run that does not fit the buffer's spare room is read here first, so
    // the buffer grows only for bytes before the NUL, as a byte-by-byte copy's
    // does: a fault or the NUL in the run is found before any reservation.
    let mut stage = core::mem::MaybeUninit::<[u8; RUN]>::uninit();
    let mut offset = bytes.len();
    while offset < max {
        let addr = ptr.checked_add(offset as u64).ok_or(EFAULT)?;
        let run = run_len(addr, max - offset);
        let filled = bytes.len();
        let direct = bytes.capacity() - filled >= run;
        let dst = if direct {
            bytes.spare_capacity_mut().as_mut_ptr() as *mut u8
        } else {
            stage.as_mut_ptr() as *mut u8
        };
        // SAFETY: `dst` has at least `run` writable bytes: the spare room when
        // `direct`, otherwise `stage`, and `run <= RUN`.
        let got = unsafe { read_run(source, dst, addr, run)? };
        // SAFETY: `read_run` initialized `got` bytes at `dst`.
        let copied = unsafe { core::slice::from_raw_parts(dst, got) };
        let nul = nul_index(copied);
        let keep = nul.unwrap_or(got);
        if !direct {
            bytes.try_reserve(keep).map_err(|_| ENOMEM)?;
            // SAFETY: `try_reserve(keep)` left `keep` spare bytes after
            // `filled`, and `stage` holds `keep` initialized bytes; the two
            // buffers are distinct.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    dst,
                    bytes.spare_capacity_mut().as_mut_ptr() as *mut u8,
                    keep,
                )
            };
        }
        // SAFETY: bytes `filled..filled + keep` are initialized.
        unsafe { bytes.set_len(filled + keep) };
        if nul.is_some() {
            return Ok(bytes);
        }
        offset += run;
    }
    Err(ENAMETOOLONG)
}

/// Read the `run` bytes at user `addr` into `dst` and return how many were
/// read: the `run` bytes in one read when the whole run passes the range check,
/// otherwise a byte at a time with the per-byte check, stopping after a NUL.
///
/// # Safety
/// `dst` has at least `run` writable bytes.
unsafe fn read_run(
    source: &mut impl UserSource,
    dst: *mut u8,
    addr: u64,
    run: usize,
) -> Result<usize, u64> {
    if source.valid(addr, run) {
        // SAFETY: the caller gives `run` writable bytes at `dst`.
        unsafe { source.read(dst, addr, run)? };
        return Ok(run);
    }
    for i in 0..run {
        let at = addr + i as u64;
        if !source.valid(at, 1) {
            return Err(EFAULT);
        }
        // SAFETY: byte `i` of the caller's `run` bytes.
        unsafe { source.read(dst.add(i), at, 1)? };
        // SAFETY: byte `i` was written just above.
        if unsafe { dst.add(i).read() } == 0 {
            return Ok(i + 1);
        }
    }
    Ok(run)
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
