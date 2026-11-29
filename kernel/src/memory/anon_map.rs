//! First-touch backing for private anonymous VMAs, including kernel user copies,
//! resolved under the address space's locks (E2.8), not PROCESS_MANAGER.
#[cfg(target_arch = "aarch64")]
use super::arch_stub::{Page, PageTableFlags, PhysFrame, Size4KiB, VirtAddr};
use super::file_map::{Access, FaultOutcome};
use super::vma::{MmapFlags, Protection};
#[cfg(target_arch = "x86_64")]
use x86_64::{
    structures::paging::{Page, PageTableFlags, PhysFrame, Size4KiB},
    VirtAddr,
};

/// Resolve a first touch of a private anonymous or shared-memory VMA of
/// `space`, whose mapping lock the caller holds shared
/// (`AddressSpace::fault_mapping`, E2.8), so the VMA cannot change meanwhile.
/// The frame is allocated and zeroed under the mapping lock alone and
/// installed under the page-table lock only if the page is still absent
/// (`install_absent`): another fault on the same page may have installed it
/// first. No PROCESS_MANAGER, and no sleep: the signal of an access that
/// cannot complete is the caller's to raise.
pub(crate) fn handle_fault(
    space: &super::address_space::AddressSpace,
    mapping: &super::address_space::Mapping,
    address: u64,
    access: Access,
) -> FaultOutcome {
    let vmas = &mapping.vmas;
    let Some(vma) = covering_vma(vmas, address) else {
        return FaultOutcome::NotFile;
    };
    let one = core::slice::from_ref(vma);
    let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
    if let Some((object, offset, prot)) = crate::ipc::shmem::population_snapshot(one, address) {
        let prepared = if permitted(prot, access) {
            object.ensure_page(offset)
        } else {
            Ok(())
        };
        let mut tables = space.tables();
        let Some(table) = tables.table.as_deref_mut() else {
            return FaultOutcome::NotFile;
        };
        if reserved_and_absent(table, vmas, address) {
            return FaultOutcome::Resolved;
        }
        if permitted(prot, access) && prepared == Err(crate::syscall::errno::ENOMEM as u64) {
            return out_of_memory();
        }
        return resolve_shm_page(table, vmas, address, access);
    }
    let Some(prot) = anonymous_protection(one, address) else {
        return FaultOutcome::NotFile;
    };
    {
        let tables = space.tables();
        let Some(table) = tables.table.as_deref() else {
            return FaultOutcome::NotFile;
        };
        if reserved_and_absent(table, one, address) {
            return FaultOutcome::Resolved;
        }
        if !permitted(prot, access) {
            return FaultOutcome::Signal(crate::signal::constants::SIGSEGV);
        }
        if table.translate(page.start_address()).is_some() {
            // Present and permitted: copy-on-write's, or a stale entry.
            return FaultOutcome::NotFile;
        }
    }
    let Some(frame) = zeroed_frame() else {
        return out_of_memory();
    };
    let mut tables = space.tables();
    let Some(table) = tables.table.as_deref_mut() else {
        let _ = super::frame_allocator::deallocate_leaf_frame(frame);
        return FaultOutcome::NotFile;
    };
    let mut install = Install { table, flags: page_flags(prot) };
    match super::address_space::install_absent(&mut install, address, frame) {
        super::address_space::Installed::Installed => {
            crate::syscall::memory_common::flush_new_mapping(page.start_address());
            FaultOutcome::Resolved
        }
        super::address_space::Installed::AlreadyMapped(frame) => {
            let _ = super::frame_allocator::deallocate_leaf_frame(frame);
            FaultOutcome::Resolved
        }
        super::address_space::Installed::Failed(frame) => {
            let _ = super::frame_allocator::deallocate_leaf_frame(frame);
            out_of_memory()
        }
    }
}

/// A process page table as `install_absent` sees it, mapping with `flags`.
struct Install<'a> {
    table: &'a mut super::process_memory::ProcessPageTable,
    flags: PageTableFlags,
}

impl super::address_space::PageInstall for Install<'_> {
    type Frame = PhysFrame<Size4KiB>;

    fn mapped(&self, address: u64) -> bool {
        self.table.translate(VirtAddr::new(address & !0xfff)).is_some()
    }

    fn install(&mut self, address: u64, frame: Self::Frame) -> Result<(), Self::Frame> {
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
        self.table.map_page(page, frame, self.flags).map_err(|_| frame)
    }
}

/// The siginfo a user access that a fault could not resolve raises with
/// `signal`: an access a mapping forbids is SEGV_ACCERR, a page past a
/// file's or object's end BUS_ADRERR, and no memory to back it (SIGKILL) the
/// kernel's.
pub(crate) fn fault_info(signal: u32, address: u64) -> crate::signal::types::SigInfo {
    match signal {
        crate::signal::constants::SIGBUS => {
            crate::signal::types::SigInfo::fault(crate::signal::constants::BUS_ADRERR, address)
        }
        crate::signal::constants::SIGSEGV => {
            crate::signal::types::SigInfo::fault(crate::signal::constants::SEGV_ACCERR, address)
        }
        _ => crate::signal::types::SigInfo::kernel(),
    }
}

/// Whether `address` lies in a VMA whose pages `map_prepared_frames` is still
/// installing, in a page it has not installed yet: the access is retried until
/// it has.
pub(crate) fn reserved_and_absent(
    table: &super::process_memory::ProcessPageTable,
    vmas: &[super::vma::Vma],
    address: u64,
) -> bool {
    covering_vma(vmas, address).is_some_and(|v| v.reservation != 0)
        && table.translate(VirtAddr::new(address)).is_none()
}

fn anonymous_protection(vmas: &[super::vma::Vma], address: u64) -> Option<Protection> {
    covering_vma(vmas, address)
        .filter(|v| v.flags.contains(MmapFlags::ANONYMOUS) && v.flags.contains(MmapFlags::PRIVATE))
        .map(|v| v.prot)
}

/// Live VMAs are disjoint and stored in descending start-address order.
fn covering_vma(vmas: &[super::vma::Vma], address: u64) -> Option<&super::vma::Vma> {
    let index = vmas.partition_point(|v| v.start.as_u64() > address);
    vmas.get(index).filter(|v| v.contains(VirtAddr::new(address)))
}

pub(crate) use crate::ipc::shmem::resolve_page as resolve_shm_page;

fn permitted(prot: Protection, access: Access) -> bool {
    match access {
        Access::Read => prot.contains(Protection::READ) || prot.contains(Protection::WRITE),
        Access::Write => prot.contains(Protection::WRITE),
        Access::Execute => prot.contains(Protection::EXEC),
    }
}

fn zeroed_frame() -> Option<PhysFrame<Size4KiB>> {
    let frame = super::frame_allocator::allocate_frame()?;
    let offset = super::physical_memory_offset();
    // SAFETY: the frame is exclusively owned and accessible through the direct map.
    unsafe {
        core::ptr::write_bytes(
            (offset + frame.start_address().as_u64()).as_mut_ptr::<u8>(),
            0,
            4096,
        );
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
    }
    Some(frame)
}

/// Install the VMA's execute permission as well as its write permission.
pub(crate) fn page_flags(prot: Protection) -> PageTableFlags {
    let mut flags = crate::syscall::memory_common::prot_to_page_flags(prot);
    if prot == Protection::NONE {
        flags.remove(PageTableFlags::USER_ACCESSIBLE);
    }
    if !prot.contains(Protection::EXEC) {
        flags.insert(PageTableFlags::NO_EXECUTE);
    }
    flags
}

/// Why a signal frame could not be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrepareWriteError {
    /// The stack cannot hold the frame: the process dies of SIGSEGV.
    Fault,
    /// The copy would have had to wait: the signal stays pending.
    Retry,
}

/// No frame for the page: counted in `/proc/breenix/kmem`, and SIGKILL for
/// the faulting process until E3 (E1 plan, 7.4).
fn out_of_memory() -> FaultOutcome {
    super::kmem::note_fault_out_of_memory();
    FaultOutcome::OutOfMemory
}
