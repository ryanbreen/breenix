//! Shm first-touch and private CoW resolution, called with the address
//! space's mapping lock held (a fault shared, a populating madvise
//! exclusive) and its page-table lock.
use crate::memory::anon_map::page_flags;
#[cfg(target_arch = "aarch64")]
use crate::memory::arch_stub::{Page, PageTableFlags, Size4KiB, VirtAddr};
use crate::memory::file_map::{Access, FaultOutcome};
use crate::memory::vma::{MmapFlags, Protection};
use crate::syscall::memory_common::PAGE_SIZE;
#[cfg(target_arch = "x86_64")]
use x86_64::{
    structures::paging::{Page, PageTableFlags, Size4KiB},
    VirtAddr,
};
pub(crate) fn resolve_page(
    table: &mut crate::memory::process_memory::ProcessPageTable,
    vmas: &[crate::memory::vma::Vma],
    address: u64,
    access: Access,
) -> FaultOutcome {
    let Some(vma) = vmas
        .iter()
        .find(|v| v.shm.is_some() && v.contains(VirtAddr::new(address)))
    else {
        return FaultOutcome::NotFile;
    };
    if !permitted(vma.prot, access) {
        return FaultOutcome::Signal(crate::signal::constants::SIGSEGV);
    }
    let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
    let mapping = vma.shm.as_ref().expect("shm VMA selected");
    // A tree mapping made through a compositor claim that has ended. Checked under the
    // page-table lock, which `window::mem::revoke_claim` takes after the claim ends, so a page
    // it removes stays removed.
    if mapping.tree_reader.as_ref().is_some_and(|reader| reader.ended()) {
        return FaultOutcome::Signal(crate::signal::constants::SIGBUS);
    }
    if mapping.object().resizing() {
        return FaultOutcome::Moving;
    }
    let offset = vma.shm_offset + page.start_address().as_u64() - vma.start.as_u64();
    if offset / PAGE_SIZE >= mapping.object().size().div_ceil(PAGE_SIZE) {
        return FaultOutcome::Signal(crate::signal::constants::SIGBUS);
    }
    // Under the mapping lock no fork copies the table: no copy wait
    // (`leaf_under_mapping_lock`).
    if let Some((_, flags)) = table.leaf_under_mapping_lock(page) {
        if vma.flags.contains(MmapFlags::PRIVATE)
            && matches!(access, Access::Write)
            && crate::memory::process_memory::is_cow_page(flags)
        {
            return if table.resolve_cow_write(address, 0) {
                FaultOutcome::Resolved
            } else {
                out_of_memory()
            };
        }
        return FaultOutcome::Resolved;
    }
    let Some(frame) = mapping.object().frame_at(offset) else {
        // First-touch backing is prepared outside PM by handle_fault/populate.
        // A resize since then took it, or kept them from preparing it.
        return FaultOutcome::Again;
    };
    let flags = if vma.flags.contains(MmapFlags::PRIVATE) && vma.prot.contains(Protection::WRITE) {
        crate::memory::process_memory::make_cow_flags(page_flags(vma.prot))
    } else {
        page_flags(vma.prot)
    };
    if !flags.contains(PageTableFlags::NO_EXECUTE) {
        crate::memory::anon_map::sync_for_execution([frame]);
    }
    let mapped = table.map_page(page, frame, flags).is_ok();
    crate::ipc::shmem::release_frame(frame);
    if !mapped {
        return out_of_memory();
    }
    if vma.flags.contains(MmapFlags::PRIVATE)
        && matches!(access, Access::Write)
        && !table.resolve_cow_write(address, 0)
    {
        return out_of_memory();
    }

    crate::syscall::memory_common::flush_new_mapping(page.start_address());
    FaultOutcome::Resolved
}

fn out_of_memory() -> FaultOutcome {
    crate::memory::kmem::note_fault_out_of_memory();
    FaultOutcome::OutOfMemory
}

fn permitted(prot: Protection, access: Access) -> bool {
    match access {
        Access::Read => prot.contains(Protection::READ) || prot.contains(Protection::WRITE),
        Access::Write => prot.contains(Protection::WRITE),
        Access::Execute => prot.contains(Protection::EXEC),
        Access::Any => prot != Protection::NONE,
    }
}
