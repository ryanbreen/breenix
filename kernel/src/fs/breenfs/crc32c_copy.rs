//! CRC-32C routines that copy the bytes they checksum (gap plan M5).
//!
//! Each computes a word's CRC from the value it stores, so a buffer and its
//! CRCs come from one read of the source: `Files::replace_extent` fills the
//! run publication writes this way, and publication need not compute the
//! CRCs again.

use super::crc32c::{self, table_byte, table_word};
use core::mem::MaybeUninit;

/// Copy `src` into `dst` and advance a running value over the bytes copied.
/// Words move at once when both slices reach an 8-byte boundary at the same
/// offset; otherwise bytes do.
macro_rules! fold_copy {
    ($crc:expr, $dst:expr, $src:expr, $word:path, $byte:path) => {{
        let (dst, src): (&mut [MaybeUninit<u8>], &[u8]) = ($dst, $src);
        assert_eq!(dst.len(), src.len(), "CRC-32C copy between slices of different lengths");
        let mut crc: u32 = $crc;
        let n = src.len();
        let offset = src.as_ptr().align_offset(8);
        // align_offset may report usize::MAX; then everything moves by byte.
        let lead = if offset == dst.as_ptr().align_offset(8) && offset <= n { offset } else { n };
        let words = (n - lead) / 8;
        for i in 0..lead {
            crc = $byte(crc, src[i]);
            dst[i] = MaybeUninit::new(src[i]);
        }
        let from = src[lead..].as_ptr().cast::<u64>();
        let to = dst[lead..].as_mut_ptr().cast::<u64>();
        for k in 0..words {
            // SAFETY: both pointers are 8-aligned (equal offsets to a
            // boundary, `lead` past it), word `k` lies inside both slices,
            // and they do not overlap (one is shared, the other exclusive).
            unsafe {
                let w = from.add(k).read();
                crc = $word(crc, u64::from_le(w));
                to.add(k).write(w);
            }
        }
        for i in lead + words * 8..n {
            crc = $byte(crc, src[i]);
            dst[i] = MaybeUninit::new(src[i]);
        }
        crc
    }};
}

/// Slicing-by-8, copying `src` into `dst` (equal lengths) as it goes.
pub fn copy_table(crc: u32, dst: &mut [MaybeUninit<u8>], src: &[u8]) -> u32 {
    fold_copy!(crc, dst, src, table_word, table_byte)
}

/// The CPU's CRC-32C instruction, copying `src` into `dst` (equal lengths).
///
/// # Safety
/// The CPU running this implements it (`crc32c::hardware_available`).
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[cfg_attr(target_arch = "aarch64", target_feature(enable = "crc"))]
pub unsafe fn copy_hardware(crc: u32, dst: &mut [MaybeUninit<u8>], src: &[u8]) -> u32 {
    fold_copy!(crc, dst, src, crc32c::hardware::word, crc32c::hardware::byte)
}

/// Copy `src` into `dst`, which must have the same length, and return the
/// CRC-32C of the bytes copied, computed from the words stored. On return
/// `dst` holds a copy of `src`, so it is initialized.
pub fn checksum_copy(dst: &mut [MaybeUninit<u8>], src: &[u8]) -> u32 {
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    if crc32c::hardware_available() {
        // SAFETY: hardware_available read the CPU and found the instruction.
        return unsafe { copy_hardware(0xffff_ffff, dst, src) } ^ 0xffff_ffff;
    }
    copy_table(0xffff_ffff, dst, src) ^ 0xffff_ffff
}
