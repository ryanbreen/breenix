//! swapon(2) and swapoff(2), for the commands of those names.
//!
//! macOS and FreeBSD have no such calls that take these arguments, so there
//! they answer ENOSYS, as a kernel without swap support does.
use crate::calls::{call, number};
use std::{ffi::CString, io, os::unix::ffi::OsStrExt, path::Path};

// swapon(2) names these flags. Their values were observed as a black box:
// what util-linux 2.41.5's swapon passes for --priority=0 and each --discard
// policy, told apart by a seccomp filter that answers each with its own error.
/// The low bits of the flags hold a priority: SWAP_FLAG_PREFER.
pub const PREFER: u32 = 0x8000;
/// The highest priority, SWAP_FLAG_PRIO_MASK.
pub const PRIORITY_MAX: u32 = 0x7fff;
/// Discard the area's pages, both once at first and as they are freed.
pub const DISCARD: u32 = 0x10000;
/// With `DISCARD`: only the whole area, once at first.
pub const DISCARD_ONCE: u32 = 0x20000;
/// With `DISCARD`: only pages as they are freed.
pub const DISCARD_PAGES: u32 = 0x40000;

/// Start swapping to the area at `path`.
pub fn on(path: &Path, flags: u32) -> io::Result<()> {
    let name = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: swapon(2) only reads the terminated name, which outlives the
    // call. Std has no such call.
    unsafe { call(number::SWAPON, [name.as_ptr() as usize, flags as usize, 0, 0, 0, 0]) }.map(drop)
}

/// Stop swapping to the area at `path`, and bring its pages back to memory.
pub fn off(path: &Path) -> io::Result<()> {
    let name = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: as in `on`.
    unsafe { call(number::SWAPOFF, [name.as_ptr() as usize, 0, 0, 0, 0, 0]) }.map(drop)
}
