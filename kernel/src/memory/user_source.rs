//! The caller's pages as the bytes of a large write (`fs::vfs::WriteSource`).
//!
//! A write copies what it writes from the frames behind the caller's pages,
//! through the kernel's direct map, with no kernel buffer of the request's
//! size between. Each frame is held by a reference of its own, taken under the
//! page-table lock while the page maps it. So the frame stays what it is when
//! another thread unmaps the page, moves it, or forks, and a store to a private
//! page while the write runs goes where a store at any other time would.
//! Page-out passes over a frame that has a second reference
//! (`swap::paging`), and reclaim passes over such a cache page
//! (`file_map::reclaim`).
//!
//! The pages are brought in before the filesystem is entered. A copy then
//! neither faults nor waits, and the filesystem may make it under its locks.
//!
//! A page of a mapping of the file that is written is copied beforehand: its
//! frame can be the page cache's, where the write puts its first bytes before it
//! copies its last ones.

use super::address_space::AddressSpace;
use super::process_memory::ProcessPageTable;
use crate::fs::vfs::{VNode, WriteSource};
use crate::syscall::errno::{EFAULT, ENOMEM};
use alloc::vec::Vec;
#[cfg(target_arch = "aarch64")]
use super::arch_stub::{Page, PageTableFlags, PhysAddr, PhysFrame, Size4KiB, VirtAddr};
#[cfg(target_arch = "x86_64")]
use x86_64::{
    structures::paging::{Page, PageTableFlags, PhysFrame, Size4KiB},
    PhysAddr, VirtAddr,
};

const PAGE: u64 = 4096;
/// Frames to a block of the list, which so needs no large allocation itself.
const BLOCK: usize = 512;
/// The most pages held in one hold of the page-table lock.
const BATCH: u64 = 64;

/// The most bytes one call holds, a quarter of memory: a buffer that is
/// larger than memory lies in swap in part. A call for more transfers this
/// many and says so.
pub(crate) fn most_held() -> usize {
    (super::frame_allocator::memory_stats().total_bytes as usize / 4).max(1 << 20)
}

/// Bytes `[at, at + len)` of the request: `len` bytes from `within` in the
/// frame `frame` of the list on.
struct Piece {
    at: usize,
    len: usize,
    frame: usize,
    within: usize,
}

/// The frames of the caller's buffers, in the order of the request.
pub(crate) struct HeldPages {
    blocks: Vec<Vec<u64>>,
    frames: usize,
    pieces: Vec<Piece>,
    len: usize,
}

impl HeldPages {
    /// For a request of at most `buffers` buffers.
    pub(crate) fn new(buffers: usize) -> Result<Self, u64> {
        let mut pieces = Vec::new();
        pieces.try_reserve_exact(buffers).map_err(|_| ENOMEM as u64)?;
        Ok(Self { blocks: Vec::new(), frames: 0, pieces, len: 0 })
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Add the caller's `len` bytes at `address`, for a write to `file`, or none
    /// of them.
    pub(crate) fn hold(&mut self, space: &AddressSpace, file: &VNode, address: u64, len: usize) -> Result<(), u64> {
        if len == 0 {
            return Ok(());
        }
        if !super::layout::is_valid_user_range(address, len) {
            return Err(EFAULT as u64);
        }
        self.pieces.try_reserve(1).map_err(|_| ENOMEM as u64)?;
        let first = self.frames;
        let held = self.hold_pages(space, file, address & !(PAGE - 1), address + len as u64);
        if held.is_err() {
            self.release_from(first);
            return held;
        }
        self.pieces.push(Piece { at: self.len, len, frame: first, within: (address & (PAGE - 1)) as usize });
        self.len += len;
        Ok(())
    }

    fn hold_pages(&mut self, space: &AddressSpace, file: &VNode, mut page: u64, end: u64) -> Result<(), u64> {
        let mut absent = false;
        while page < end {
            self.reserve()?;
            let before = page;
            let mut of_file = false;
            {
                let mapping = space.read();
                let tables = space.tables();
                let table = tables.table.as_deref().ok_or(EFAULT as u64)?;
                let most = end.min(page + BATCH * PAGE);
                // The pages below it are of a mapping that was looked at.
                let mut seen = page;
                while page < most && self.room() != 0 {
                    if page >= seen {
                        let vma = mapping.vma_at(page);
                        of_file = vma.and_then(|vma| vma.backing.as_ref()).is_some_and(|binding| binding.maps(file));
                        if of_file {
                            break;
                        }
                        seen = vma.map_or(page + PAGE, |vma| vma.end.as_u64());
                    }
                    let Some(frame) = holdable(table, page) else { break };
                    if super::frame_allocator::acquire_leaf_mapping(frame).is_err() {
                        break;
                    }
                    self.push(frame);
                    page += PAGE;
                }
            }
            if page != before {
                absent = false;
                continue;
            }
            // The user copy brings the page in, or finds that there is none. A
            // page that is there and cannot be held is a device's, and one can
            // be paged out again before it is held: such a page is copied.
            if absent || of_file {
                self.push(copied(page)?);
                page += PAGE;
                absent = false;
            } else {
                let mut byte = 0u8;
                crate::syscall::userptr::read_user_bytes(&mut byte, page, 1)?;
                absent = true;
            }
        }
        Ok(())
    }

    /// Room for a frame, in a block that has some.
    fn reserve(&mut self) -> Result<(), u64> {
        if self.room() == 0 {
            let mut block = Vec::new();
            block.try_reserve_exact(BLOCK).map_err(|_| ENOMEM as u64)?;
            self.blocks.try_reserve(1).map_err(|_| ENOMEM as u64)?;
            self.blocks.push(block);
        }
        Ok(())
    }

    fn room(&self) -> usize {
        self.blocks.len() * BLOCK - self.frames
    }

    /// `reserve` made the room.
    fn push(&mut self, frame: PhysFrame<Size4KiB>) {
        self.blocks[self.frames / BLOCK].push(frame.start_address().as_u64());
        self.frames += 1;
    }

    fn release_from(&mut self, first: usize) {
        while self.frames > first {
            self.frames -= 1;
            if let Some(frame) = self.blocks[self.frames / BLOCK].pop() {
                ProcessPageTable::release_owned_frame(PhysFrame::containing_address(PhysAddr::new(frame)));
            }
        }
        self.blocks.truncate(first.div_ceil(BLOCK));
    }
}

impl Drop for HeldPages {
    fn drop(&mut self) {
        self.release_from(0);
    }
}

/// The frame of `page`, if the process can read it and it is memory that
/// counts its references. The caller holds the mapping lock.
fn holdable(table: &ProcessPageTable, page: u64) -> Option<PhysFrame<Size4KiB>> {
    let (frame, flags) = table.leaf_under_mapping_lock(Page::containing_address(VirtAddr::new(page)))?;
    (flags.contains(PageTableFlags::PRESENT | PageTableFlags::USER_ACCESSIBLE)
        && !flags.contains(PageTableFlags::NO_CACHE)
        && table.owns_image_page(page))
    .then_some(frame)
}

/// A copy of the caller's page at `page` in a frame of its own, with the
/// reference that `HeldPages` gives up.
fn copied(page: u64) -> Result<PhysFrame<Size4KiB>, u64> {
    let frame = super::frame_allocator::allocate_frame().ok_or(ENOMEM as u64)?;
    super::frame_metadata::frame_register(frame);
    let target = (super::physical_memory_offset().as_u64() + frame.start_address().as_u64()) as *mut u8;
    let read = crate::syscall::userptr::read_user_bytes(target, page, PAGE as usize);
    if let Err(error) = read {
        ProcessPageTable::release_owned_frame(frame);
        return Err(error);
    }
    Ok(frame)
}

impl WriteSource for HeldPages {
    fn copy_to(&self, mut at: usize, mut out: &mut [u8]) {
        let direct = super::physical_memory_offset().as_u64();
        let mut index = self.pieces.partition_point(|piece| piece.at + piece.len <= at);
        while !out.is_empty() {
            let piece = &self.pieces[index];
            let into = piece.within + (at - piece.at);
            let (frame, within) = (piece.frame + into / PAGE as usize, into % PAGE as usize);
            let count = out.len().min(PAGE as usize - within).min(piece.at + piece.len - at);
            let source = direct + self.blocks[frame / BLOCK][frame % BLOCK] + within as u64;
            let (target, rest) = out.split_at_mut(count);
            // SAFETY: this list's reference keeps the frame allocated, the
            // direct map covers it, and the piece lies within it. The process
            // may be storing to it, as it may during any write(2). `out` can be
            // the same page of the page cache, so the regions may overlap.
            unsafe { core::ptr::copy(source as *const u8, target.as_mut_ptr(), count) };
            out = rest;
            at += count;
            if at == piece.at + piece.len {
                index += 1;
            }
        }
    }
}
