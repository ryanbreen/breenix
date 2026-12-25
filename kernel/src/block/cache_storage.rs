//! A cached buffer's bytes: frame-backed blocks and the heap, moved verbatim
//! from cache.rs (DEV-359(4)(b)) so tests/rustiness_regressions_test.py builds
//! this file whole under Miri.

use super::BlockError;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

/// Frame-backed storage (docs/plans/e3-page-cache.md 14): a block of 2^order
/// frames of the reclaimable class. In the kernel it comes from the frame
/// allocator and is reached through the direct map; a host fixture stands
/// it in with a page-aligned allocation of the same size. A new block's
/// bytes are uninitialized, so it is filled through its raw pointer, and its
/// slices cover only the `len` bytes it was filled with.
pub(crate) mod frames {
    pub const FRAME: usize = 4096;

    /// The order of the smallest block of frames that holds `len` bytes.
    pub fn order(len: usize) -> u8 {
        len.div_ceil(FRAME).max(1).next_power_of_two().trailing_zeros() as u8
    }

    #[cfg(any(target_os = "none", target_os = "breenix"))]
    pub struct Block {
        lease: Option<crate::memory::frame_meta::BlockLease>,
        bytes: *mut u8,
        len: usize,
    }

    #[cfg(any(target_os = "none", target_os = "breenix"))]
    impl Block {
        fn try_new(order: u8) -> Option<Self> {
            Self::try_new_in(order, crate::memory::kmem::Ctx::Normal)
        }

        #[track_caller]
        fn try_new_in(order: u8, ctx: crate::memory::kmem::Ctx) -> Option<Self> {
            use crate::memory::{frame_allocator, zone::Want};
            let lease = frame_allocator::alloc_pages(order, Want::Any, ctx).ok()?;
            let at = crate::memory::physical_memory_offset().as_u64() + lease.pfn() * FRAME as u64;
            Some(Self { lease: Some(lease), bytes: at as *mut u8, len: 0 })
        }

        /// Try a direct-map copy without reclaim before the caller falls back
        /// to its usual allocation. The caller picks sizes that use the whole block.
        #[track_caller]
        pub(crate) fn try_copy_no_reclaim(from: &[u8]) -> Option<Self> {
            Self::try_new_in(order(from.len()), crate::memory::kmem::Ctx::NoReclaim)
                .map(|block| block.initialize(from))
        }

        /// A direct-map block without reclaim, as `try_copy_no_reclaim`,
        /// whose `len` bytes `fill` writes in place: the caller's one copy
        /// of its source. `fill` returns the bytes it initialized; when they
        /// are not the `len` bytes it was given, the block is cleared to 0,
        /// so a byte nobody wrote cannot be read through it.
        #[track_caller]
        pub(crate) fn try_fill_no_reclaim(
            len: usize,
            fill: impl for<'x> FnOnce(&'x mut [core::mem::MaybeUninit<u8>]) -> &'x mut [u8],
        ) -> Option<Self> {
            let mut block = Self::try_new_in(order(len), crate::memory::kmem::Ctx::NoReclaim)?;
            // SAFETY: the new block owns at least `len` bytes at `bytes`, which
            // no other reference reaches; MaybeUninit admits their contents.
            let back = fill(unsafe { core::slice::from_raw_parts_mut(block.bytes.cast(), len) });
            if !core::ptr::eq(back.as_ptr(), block.bytes) || back.len() != len {
                // SAFETY: as above; this initializes the `len` bytes.
                unsafe { core::ptr::write_bytes(block.bytes, 0, len) };
            }
            block.len = len;
            Some(block)
        }

        /// The frames the block holds, which its drop returns.
        pub fn frames(&self) -> usize {
            1 << self.lease.as_ref().map_or(0, |lease| lease.order())
        }

        /// The block's first frame, which names its zone.
        pub fn pfn(&self) -> u64 {
            self.lease.as_ref().map_or(0, |lease| lease.pfn())
        }
    }

    #[cfg(any(target_os = "none", target_os = "breenix"))]
    impl Drop for Block {
        fn drop(&mut self) {
            if let Some(lease) = self.lease.take() {
                // A refused return leaks the block, and return_block counts it.
                let _ = crate::memory::frame_allocator::return_block(lease);
            }
        }
    }

    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    pub struct Block {
        layout: core::alloc::Layout,
        bytes: *mut u8,
        len: usize,
    }

    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    impl Block {
        fn try_new(order: u8) -> Option<Self> {
            let layout = core::alloc::Layout::from_size_align(FRAME << order, FRAME).ok()?;
            // SAFETY: the layout has a nonzero size.
            let bytes = unsafe { alloc::alloc::alloc(layout) };
            (!bytes.is_null()).then_some(Self { layout, bytes, len: 0 })
        }

        /// The frames the block stands in for, which its drop returns.
        pub fn frames(&self) -> usize {
            self.layout.size() / FRAME
        }

        /// The frame number its address stands for.
        pub fn pfn(&self) -> u64 {
            self.bytes as u64 / FRAME as u64
        }
    }

    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    impl Drop for Block {
        fn drop(&mut self) {
            // SAFETY: allocated with this layout in try_new.
            unsafe { alloc::alloc::dealloc(self.bytes, self.layout) };
        }
    }

    impl Block {
        /// The smallest block that holds `from`, holding a copy of it.
        pub fn try_copy(from: &[u8]) -> Option<Self> {
            Self::try_new(order(from.len())).map(|block| block.initialize(from))
        }

        fn initialize(mut self, from: &[u8]) -> Self {
            debug_assert!(from.len() <= self.frames() * FRAME);
            // SAFETY: the new block owns at least `from.len()` bytes at
            // `bytes`, which no reference reaches and `from` cannot overlap.
            unsafe { core::ptr::copy_nonoverlapping(from.as_ptr(), self.bytes, from.len()) };
            self.len = from.len();
            self
        }

        pub fn as_slice(&self) -> &[u8] {
            // SAFETY: the block owns its first `len` bytes until it drops,
            // and try_copy or try_fill_no_reclaim wrote them.
            unsafe { core::slice::from_raw_parts(self.bytes, self.len) }
        }

        pub fn as_mut_slice(&mut self) -> &mut [u8] {
            // SAFETY: as as_slice, and `&mut self` makes this the only view.
            unsafe { core::slice::from_raw_parts_mut(self.bytes, self.len) }
        }
    }

    // SAFETY: a block is plain memory owned by one Buffer; shared access is
    // read-only, and writes need `&mut`.
    unsafe impl Send for Block {}
    unsafe impl Sync for Block {}
}

/// The bytes the buffers hold now, in slab objects and in whole frames, by
/// `Storage::frames`: `/proc/meminfo` counts the first beside the slabs they
/// lie in.
pub(crate) static HELD: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// A buffer's bytes: frames for a block of a frame or more (a 16 KiB BreenFS
/// node is an order-2 block, a 4 KiB ext2 block one frame), and a slab object
/// for a smaller one, such as the 512-byte sectors a commit stages, which a
/// frame would hold eight times over.
pub(super) enum Storage {
    Frames(frames::Block),
    Heap(Vec<u8>),
}

impl Storage {
    /// The bytes a buffer of `len` bytes takes from memory.
    pub(super) fn charged(len: usize) -> usize {
        if len >= frames::FRAME {
            frames::FRAME << frames::order(len)
        } else {
            len
        }
    }

    pub(super) fn try_copy(bytes: &[u8]) -> Result<Self, BlockError> {
        let copy = if bytes.len() >= frames::FRAME {
            Self::Frames(frames::Block::try_copy(bytes).ok_or(BlockError::OutOfMemory)?)
        } else {
            let mut copy = Vec::new();
            copy.try_reserve_exact(bytes.len()).map_err(|_| BlockError::OutOfMemory)?;
            copy.extend_from_slice(bytes);
            Self::Heap(copy)
        };
        let (kind, size) = copy.held();
        HELD[kind].fetch_add(size, Ordering::Relaxed);
        Ok(copy)
    }

    /// Where `HELD` counts it, and the bytes it takes.
    fn held(&self) -> (usize, usize) {
        match self {
            Self::Frames(block) => (1, block.frames() * frames::FRAME),
            Self::Heap(bytes) => (0, bytes.capacity()),
        }
    }

    /// The frames dropping this storage returns: a slab object's bytes go
    /// back to the slab, which gives whole frames back on its own (E1 7.2).
    pub(super) fn frames(&self) -> usize {
        match self {
            Self::Frames(block) => block.frames(),
            Self::Heap(_) => 0,
        }
    }

    /// The first frame of frame-backed storage, which names its zone.
    pub(super) fn pfn(&self) -> Option<u64> {
        match self {
            Self::Frames(block) => Some(block.pfn()),
            Self::Heap(_) => None,
        }
    }

    pub(super) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Frames(block) => block.as_slice(),
            Self::Heap(bytes) => bytes,
        }
    }

    pub(super) fn as_mut_slice(&mut self) -> &mut [u8] {
        match self {
            Self::Frames(block) => block.as_mut_slice(),
            Self::Heap(bytes) => bytes,
        }
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        let (kind, size) = self.held();
        HELD[kind].fetch_sub(size, Ordering::Relaxed);
    }
}
