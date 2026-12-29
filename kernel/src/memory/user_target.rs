//! The caller's buffer as a read's target (`fs::vfs::ReadTarget`;
//! docs/plans/seq-read-zero-copy-20261207.md): file bytes copied from a cache
//! page straight into the frames behind the caller's pages, through the
//! kernel's direct map, with no kernel buffer between.
//!
//! Each run of copies holds the address space's mapping lock shared from
//! `begin` to `end`. That is the pin: munmap, mprotect, madvise, brk, fork's
//! copy and the exec teardown take the lock exclusive, and a fault changes
//! only an absent or copy-on-write entry, not a present, writable one, so the
//! frames resolved in the run stay their pages' frames and stay writable by
//! the process until `end`, which forgets them. The run reads the page
//! tables without the copy wait: a fork cannot copy until it has the run's
//! lock exclusive, so the run never finds a copy
//! (`ProcessPageTable::leaf_under_mapping_lock`).
//! claim-lint:ok: kernel/src/syscall/mmap.rs and kernel/src/syscall/memory_advice.rs take `change_current`; kernel/src/process/manager.rs ForkCopy::copy takes `change`.
//!
//! A page whose frame is not one a read may write
//! directly (`user_frames::direct_vma`, `direct_entry`) stops the read before
//! it; the caller copies that piece through the fault-handling user copy.

use super::address_space::{AddressSpace, Mapping, MappingRead};
use super::process_memory::COW_FLAG;
use super::user_frames::{bounding_pages, direct_vma, FrameWindow, PAGE};
use crate::fs::vfs::ReadTarget;
#[cfg(target_arch = "aarch64")]
use super::arch_stub::{Page, PageTableFlags, Size4KiB, VirtAddr};
#[cfg(target_arch = "x86_64")]
use x86_64::{
    structures::paging::{Page, PageTableFlags, Size4KiB},
    VirtAddr,
};

/// `[base, base + len)` of an address space, as a read's target.
pub(crate) struct UserPages<'a> {
    space: &'a AddressSpace,
    base: u64,
    len: usize,
    /// The mapping lock, from `begin` to `end`.
    held: Option<MappingRead<'a>>,
    /// Frames resolved in this run.
    window: FrameWindow,
    /// The kernel's direct map of physical memory.
    direct: u64,
}

impl<'a> UserPages<'a> {
    /// The caller checked that `[base, base + len)` is a user range.
    pub(crate) fn new(space: &'a AddressSpace, base: u64, len: usize) -> Self {
        Self {
            space,
            base,
            len,
            held: None,
            window: FrameWindow::new(),
            direct: super::physical_memory_offset().as_u64(),
        }
    }

    /// Resolve the frames of the pages from `page` to the end of the range,
    /// up to a window's worth, under the page-table lock.
    fn resolve_from(&mut self, page: u64) {
        let Self { space, base, len, held, window, .. } = self;
        let Some(mapping) = held.as_deref() else {
            window.clear();
            return;
        };
        let end = (*base + *len as u64 + PAGE - 1) & !(PAGE - 1);
        let tables = space.tables();
        let Some(table) = tables.table.as_deref() else {
            window.clear();
            return;
        };
        // Pages below this lie in an area already found direct.
        let mut area_end = 0u64;
        window.fill(page, end, |at| {
            if at >= area_end {
                area_end = direct_area_end(mapping, at)?;
            }
            let (frame, flags) =
                table.leaf_under_mapping_lock(Page::<Size4KiB>::containing_address(VirtAddr::new(at)))?;
            direct_entry(flags).then(|| frame.start_address().as_u64())
        });
    }
}

/// The end of the area holding `at` when its pages may be written directly:
/// the program break's heap, or a `direct_vma` VMA.
fn direct_area_end(mapping: &Mapping, at: u64) -> Option<u64> {
    if mapping.heap_start <= at && at < mapping.heap_end {
        return Some(mapping.heap_end);
    }
    let vma = mapping.vma_at(at)?;
    direct_vma(vma.flags.bits(), vma.backing.is_some(), vma.shm.is_some(), vma.reservation != 0)
        .then(|| vma.end.as_u64())
}

/// A leaf the process may write now: present, user-accessible, writable,
/// not copy-on-write, and cacheable.
fn direct_entry(flags: PageTableFlags) -> bool {
    flags.contains(PageTableFlags::PRESENT | PageTableFlags::USER_ACCESSIBLE | PageTableFlags::WRITABLE)
        && !flags.contains(COW_FLAG)
        && !flags.contains(PageTableFlags::NO_CACHE)
}

impl ReadTarget for UserPages<'_> {
    fn wanted(&self) -> usize {
        self.len
    }

    fn clip(&mut self, length: usize) {
        self.len = self.len.min(length);
    }

    fn begin(&mut self) {
        self.window.clear();
        self.held = Some(self.space.read());
    }

    fn end(&mut self) {
        self.window.clear();
        self.held = None;
    }

    fn ready(&mut self, at: usize, count: usize) -> bool {
        if count == 0 {
            return true;
        }
        let (first, last) = bounding_pages(self.base + at as u64, count);
        let held = |window: &FrameWindow| window.frame(first).is_some() && window.frame(last).is_some();
        if !held(&self.window) {
            self.resolve_from(first);
        }
        held(&self.window)
    }

    unsafe fn put(&mut self, at: usize, src: *const u8, count: usize) {
        let mut done = 0;
        while done < count {
            let address = self.base + (at + done) as u64;
            let within = address & (PAGE - 1);
            let piece = (count - done).min((PAGE - within) as usize);
            let frame = self.window.frame(address - within).expect("ready resolved the page");
            // SAFETY: the mapping lock keeps `frame` this page's private,
            // writable frame (module docs), and the piece lies within it.
            // `src` is readable for `count` bytes by the method's contract;
            // it is a cache page, not a private anonymous frame.
            unsafe { core::ptr::copy_nonoverlapping(src.add(done), (self.direct + frame + within) as *mut u8, piece) };
            done += piece;
        }
    }

    fn zero(&mut self, at: usize, count: usize) {
        let mut done = 0;
        while done < count {
            let address = self.base + (at + done) as u64;
            let within = address & (PAGE - 1);
            let piece = (count - done).min((PAGE - within) as usize);
            let frame = self.window.frame(address - within).expect("ready resolved the page");
            // SAFETY: as for `put`.
            unsafe { core::ptr::write_bytes((self.direct + frame + within) as *mut u8, 0, piece) };
            done += piece;
        }
    }
}
