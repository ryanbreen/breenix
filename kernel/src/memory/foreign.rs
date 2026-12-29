//! The user memory of a process other than the running one, for a tracer and
//! for process_vm_readv(2) and process_vm_writev(2) (`syscall::ptrace`). The
//! bytes go through the kernel's direct map, a page at a time, with the
//! permissions the process's own accesses have: a page it may not read is not
//! read, and one it may not write is not written.

use super::address_space::{AddressSpace, Lookup};
#[cfg(target_arch = "aarch64")]
use super::arch_stub::{Page, PageTableFlags, PhysFrame, Size4KiB, VirtAddr};
use super::fault::{self, Regime};
use super::file_map::Access;
use super::process_memory::is_cow_page;
#[cfg(target_arch = "x86_64")]
use x86_64::{
    structures::paging::{Page, PageTableFlags, PhysFrame, Size4KiB},
    VirtAddr,
};

pub(crate) const PAGE: usize = 4096;

/// Read the bytes at `address` into `buffer`, which ends in the same page.
/// The caller may wait. False when the process could not read them itself.
pub(crate) fn read(space: &AddressSpace, address: u64, buffer: &mut [u8]) -> bool {
    let length = buffer.len();
    access(space, address, length, Access::Read, |bytes, _| {
        // SAFETY: `access` gives the direct-map address of `length` bytes in a
        // frame that cannot be freed meanwhile, and `buffer` is the kernel's.
        unsafe { core::ptr::copy_nonoverlapping(bytes, buffer.as_mut_ptr(), length) }
    })
}

/// Write `bytes` at `address`; they end in the same page. The caller may wait.
/// False when the process could not write them itself.
pub(crate) fn write(space: &AddressSpace, address: u64, bytes: &[u8]) -> bool {
    access(space, address, bytes.len(), Access::Write, |to, frame| {
        // SAFETY: as in `read`; the page is the process's own to write, or one
        // it shares by its own mapping, and a copy is not being made of it,
        // because the page-table lock is held.
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len()) };
        if let Some(frame) = frame {
            super::anon_map::sync_for_execution([frame]);
        }
    })
}

/// Whether the process could write `length` bytes, at most a page, at
/// `address`: their pages are there afterwards. The caller may wait.
pub(crate) fn may_write(space: &AddressSpace, address: u64, length: usize) -> bool {
    let last = address.checked_add(length as u64 - 1);
    last.is_some_and(|last| [address, last].iter().all(|&byte| access(space, byte, 1, Access::Write, |_, _| ())))
}

/// Store `new` in the aligned word at `address` if it holds `old`, in one step
/// for every thread that can reach the word: whether it did. None when the
/// process could not write it itself. The caller may wait.
pub(crate) fn exchange_u32(space: &AddressSpace, address: u64, old: u32, new: u32) -> Option<bool> {
    use core::sync::atomic::{AtomicU32, Ordering};
    if address % 4 != 0 {
        return None;
    }
    let mut stored = false;
    let reached = access(space, address, 4, Access::Write, |word, _| {
        // SAFETY: as in `write`, and the word is aligned. The process's threads
        // reach it only by accesses of their own, which are atomic to this one.
        let word = unsafe { AtomicU32::from_ptr(word.cast()) };
        stored = word.compare_exchange(old, new, Ordering::AcqRel, Ordering::Acquire).is_ok();
    });
    reached.then_some(stored)
}

/// Give `copy` the direct-map address of `address`, once the page is there
/// and permits `kind`, and the frame when code can run from it. The
/// page-table lock is held for the copy, so the page stays as it was found.
fn access(
    space: &AddressSpace,
    address: u64,
    length: usize,
    kind: Access,
    copy: impl FnOnce(*mut u8, Option<PhysFrame<Size4KiB>>),
) -> bool {
    let offset = address as usize % PAGE;
    if offset + length > PAGE || !super::layout::is_valid_user_range(address, length) {
        return false;
    }
    let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
    // Each round finds the page, or resolves one fault as the process's own
    // access would: absent, then shared copy-on-write. Reclaim can take the
    // page again in between, so there are a few to spare.
    for _ in 0..16 {
        let leaf = {
            let tables = space.tables();
            let Some(table) = tables.table.as_deref() else {
                return false;
            };
            let leaf = table.get_page_info(page);
            if let Some((frame, flags)) = leaf {
                if !flags.contains(PageTableFlags::USER_ACCESSIBLE) {
                    return false;
                }
                if kind == Access::Read || flags.contains(PageTableFlags::WRITABLE) && !is_cow_page(flags) {
                    let base = super::physical_memory_offset().as_u64() + frame.start_address().as_u64();
                    let runs = !flags.contains(PageTableFlags::NO_EXECUTE);
                    copy((base + offset as u64) as *mut u8, runs.then_some(frame));
                    return true;
                }
            }
            leaf
        };
        let regime = Regime::foreign();
        let end = match leaf {
            Some((_, flags)) if is_cow_page(flags) => fault::resolve(&regime, space, false, |_| {
                let mut tables = space.tables();
                let Some(table) = tables.table.as_deref_mut() else {
                    return Lookup::Unhandled;
                };
                if table.resolve_cow_write(address, super::address_space::current_pid()) {
                    Lookup::Resolved
                } else {
                    fault::cow_unresolved(table, address)
                }
            }),
            _ => fault::mapping_fault(&regime, space, address, kind, leaf.is_none(), false),
        };
        if !fault::retried(false, end) {
            return false;
        }
    }
    false
}
