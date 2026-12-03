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

/// Copy the pathname at user `ptr`, without its NUL, reading at most `max`
/// bytes.
pub fn copy_path(source: &mut impl UserSource, ptr: u64, max: usize) -> Result<Vec<u8>, u64> {
    if ptr == 0 || !source.valid(ptr, 1) {
        return Err(EFAULT);
    }
    let mut bytes = Vec::<u8>::new();
    bytes.try_reserve(256).map_err(|_| ENOMEM)?;
    for offset in 0..max {
        let addr = match ptr.checked_add(offset as u64) {
            Some(addr) if source.valid(addr, 1) => addr,
            _ => return Err(EFAULT),
        };
        let mut byte = 0u8;
        // SAFETY: `byte` is one writable byte.
        unsafe { source.read(&mut byte, addr, 1)? };
        if byte == 0 {
            return Ok(bytes);
        }
        bytes.try_reserve(1).map_err(|_| ENOMEM)?;
        bytes.push(byte);
    }
    Err(ENAMETOOLONG)
}
