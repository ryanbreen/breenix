//! Virtual Memory Area (VMA) management
//!
//! This module provides data structures and functions for managing virtual memory regions
//! in a process's address space. VMAs represent contiguous mapped regions with specific
//! permissions and flags.

#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::VirtAddr;
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

/// Start and end of the mmap allocation region.
///
/// Re-exported from `memory::layout` rather than redeclared here: this used
/// to be a second, hardcoded (non-`#[cfg]`) definition of the same region
/// that happened to agree with `layout`'s x86_64 values and silently
/// diverged from `layout`'s aarch64 values, which is what caused #729 B4-a
/// (`layout::is_valid_user_range`'s mmap arm validated against a region no
/// allocator ever actually used). One definition now; see
/// `layout::MMAP_REGION_START`'s doc comment for the full story.
pub use crate::memory::layout::{MMAP_REGION_END, MMAP_REGION_START};

/// Memory protection flags (PROT_* constants from mmap)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Protection(u32);

impl Protection {
    #[allow(dead_code)]
    pub const NONE: Self = Self(0);
    #[allow(dead_code)]
    pub const READ: Self = Self(1);
    pub const WRITE: Self = Self(2);
    #[allow(dead_code)]
    pub const EXEC: Self = Self(4);

    #[allow(dead_code)]
    pub fn bits(&self) -> u32 {
        self.0
    }

    pub fn contains(&self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub fn from_bits_truncate(bits: u32) -> Self {
        Self(bits)
    }

    /// The protection `bits` name, or None if they include a bit that is not
    /// PROT_READ, PROT_WRITE or PROT_EXEC.
    pub fn from_bits(bits: u32) -> Option<Self> {
        (bits & !(Self::READ.0 | Self::WRITE.0 | Self::EXEC.0) == 0).then_some(Self(bits))
    }

    /// The protection a mapping asked for as `self` gets: when
    /// `reads_execute` (`address_space::read_implies_exec`), a readable one is
    /// executable too.
    pub fn implied(self, reads_execute: bool) -> Self {
        if reads_execute && self.contains(Self::READ) { Self(self.0 | Self::EXEC.0) } else { self }
    }
}

/// Memory mapping flags (MAP_* constants from mmap)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MmapFlags(u32);

impl MmapFlags {
    #[allow(dead_code)]
    pub const SHARED: Self = Self(0x01);
    pub const PRIVATE: Self = Self(0x02);
    pub const FIXED: Self = Self(0x10);
    pub const ANONYMOUS: Self = Self(0x20);
    /// MAP_32BIT, which mmap(2) has on x86-64 alone.
    const FIRST_2_GB: u32 = if cfg!(target_arch = "x86_64") { 0x40 } else { 0 };
    pub const POPULATE: Self = Self(0x8000);
    pub const FIXED_NOREPLACE: Self = Self(0x10_0000);
    /// Lock the mapping as mlock(2) does.
    pub const LOCKED: Self = Self(0x2000);

    #[allow(dead_code)]
    pub fn empty() -> Self {
        Self(0)
    }

    #[allow(dead_code)]
    pub fn bits(&self) -> u32 {
        self.0
    }

    pub fn contains(&self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub fn from_bits_truncate(bits: u32) -> Self {
        Self(bits)
    }

    /// Whether the mapping has to lie in the first 2 gigabytes: MAP_32BIT without
    /// a fixed address, which sets it aside (mmap(2)). The mmap region starts far
    /// above them, so such a mapping has no room (ENOMEM).
    pub fn wants_first_2_gb(&self) -> bool {
        self.0 & Self::FIRST_2_GB != 0 && self.0 & (Self::FIXED.0 | Self::FIXED_NOREPLACE.0) == 0
    }
}

/// The first byte after a range of user addresses. It is a number, not an
/// address: on x86-64 the last user page ends at 0x8000_0000_0000, which is not
/// canonical, and `VirtAddr` panics on it. The ends of user ranges are this or
/// a plain `u64`, and no `VirtAddr` or `Page` is made of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RangeEnd(u64);

impl RangeEnd {
    pub const fn new(end: u64) -> Self {
        Self(end)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

/// The pages of `[addr, addr + length)`, for a page-aligned `addr`. None when
/// they would pass the end of user memory.
pub fn user_pages(addr: u64, length: u64) -> Option<core::ops::Range<u64>> {
    let end = length.checked_next_multiple_of(4096)?.checked_add(addr)?;
    (end <= crate::memory::layout::USER_STACK_REGION_END).then_some(addr..end)
}

/// A Virtual Memory Area represents a contiguous mapped region. Not `Clone`:
/// a file VMA's binding is registered per address space (see
/// `file_map::fork_vmas`).
#[derive(Debug)]
#[allow(dead_code)]
pub struct Vma {
    pub(crate) file_name: Option<alloc::sync::Arc<crate::fs::vfs::held_names::HeldName>>,
    pub(crate) file_offset: u64,
    /// Start address (page-aligned)
    pub start: VirtAddr,
    /// Its end (page-aligned)
    pub end: RangeEnd,
    /// Memory protection flags
    pub prot: Protection,
    /// Memory mapping flags
    pub flags: MmapFlags,
    /// The file side of a file-backed mapping.
    pub backing: Option<super::file_map::Binding>,
    /// Object reference and attachment token, retained across fork and splits.
    pub shm: Option<crate::ipc::shmem::ShmMapping>,
    /// Object byte offset corresponding to `start`.
    pub shm_offset: u64,
    /// The file is on a noexec mount: the mapping never gains execute
    /// permission (mount(2), mprotect(2)).
    pub noexec: bool,
    /// Nonzero while `map_prepared_frames` is still installing this VMA's
    /// pages: the token of that call. Faults and kernel copies into a page it
    /// has not installed yet retry, and the pieces a split leaves keep it.
    pub reservation: u64,
    /// Where this VMA's next forward fault would land, and its window
    /// (`memory::fault_ahead`). Each piece of a split and each fork copy
    /// starts afresh.
    pub ahead: super::fault_ahead::FaultAhead,
}

impl Vma {
    /// Create a new VMA with the given parameters
    pub fn new(start: VirtAddr, end: RangeEnd, prot: Protection, flags: MmapFlags) -> Self {
        Self {
            start,
            end,
            prot,
            flags,
            file_name: None,
            file_offset: 0,
            backing: None,
            shm: None,
            shm_offset: 0,
            noexec: false,
            reservation: 0,
            ahead: super::fault_ahead::FaultAhead::new(),
        }
    }

    /// `[start, end)` of this anonymous VMA, as a split leaves it.
    pub fn piece(&self, start: VirtAddr, end: RangeEnd) -> Self {
        Self {
            file_name: self.file_name.clone(),
            file_offset: self.file_offset + start.as_u64() - self.start.as_u64(),
            noexec: self.noexec,
            reservation: self.reservation,
            shm: self.shm.clone(),
            shm_offset: self.shm_offset + start.as_u64() - self.start.as_u64(),
            ..Self::new(start, end, self.prot, self.flags)
        }
    }

    /// Rebind an existing VMA without manufacturing a close/open event.
    /// Extra pieces of a split continue to use `piece`'s normal open accounting.
    pub fn replacement_piece(&mut self, start: VirtAddr, end: RangeEnd) -> Self {
        Self {
            file_name: self.file_name.clone(),
            file_offset: self.file_offset + start.as_u64() - self.start.as_u64(),
            noexec: self.noexec,
            reservation: self.reservation,
            shm: self.shm.as_mut().map(|mapping| mapping.replacement()),
            shm_offset: self.shm_offset + start.as_u64() - self.start.as_u64(),
            ..Self::new(start, end, self.prot, self.flags)
        }
    }

    /// Check if this VMA contains the given address
    #[allow(dead_code)]
    pub fn contains(&self, addr: VirtAddr) -> bool {
        addr >= self.start && addr.as_u64() < self.end.as_u64()
    }

    /// Check if this VMA overlaps with another VMA
    #[allow(dead_code)]
    pub fn overlaps(&self, other: &Vma) -> bool {
        self.start.as_u64() < other.end.as_u64() && other.start.as_u64() < self.end.as_u64()
    }

    /// Get the size of this VMA in bytes
    #[allow(dead_code)]
    pub fn size(&self) -> u64 {
        self.end.as_u64() - self.start.as_u64()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vma_contains() {
        let vma = Vma::new(
            VirtAddr::new(0x1000),
            RangeEnd::new(0x2000),
            Protection::READ,
            MmapFlags::PRIVATE,
        );

        assert!(vma.contains(VirtAddr::new(0x1000)));
        assert!(vma.contains(VirtAddr::new(0x1500)));
        assert!(vma.contains(VirtAddr::new(0x1fff)));
        assert!(!vma.contains(VirtAddr::new(0x2000)));
        assert!(!vma.contains(VirtAddr::new(0x500)));
    }

    #[test]
    fn test_vma_overlaps() {
        let vma1 = Vma::new(
            VirtAddr::new(0x1000),
            RangeEnd::new(0x2000),
            Protection::READ,
            MmapFlags::PRIVATE,
        );
        let vma2 = Vma::new(
            VirtAddr::new(0x1500),
            RangeEnd::new(0x2500),
            Protection::READ,
            MmapFlags::PRIVATE,
        );
        let vma3 = Vma::new(
            VirtAddr::new(0x3000),
            RangeEnd::new(0x4000),
            Protection::READ,
            MmapFlags::PRIVATE,
        );

        assert!(vma1.overlaps(&vma2));
        assert!(vma2.overlaps(&vma1));
        assert!(!vma1.overlaps(&vma3));
        assert!(!vma3.overlaps(&vma1));
    }
}
