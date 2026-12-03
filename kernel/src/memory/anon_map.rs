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
/// first. A private anonymous fault that continues its VMA's last forward
/// run maps the pages after it too (`fault_ahead`). No PROCESS_MANAGER, and
/// no sleep: the signal of an access that cannot complete is the caller's to
/// raise. A fault taken on an absent entry (`absent`) whose page another
/// fault has mapped since runs again (`fault_ahead::fill`).
pub(crate) fn handle_fault(
    space: &super::address_space::AddressSpace,
    mapping: &super::address_space::Mapping,
    address: u64,
    access: Access,
    absent: bool,
) -> FaultOutcome {
    let vmas = &mapping.vmas;
    let Some(vma) = covering_vma(vmas, address) else {
        return FaultOutcome::NotFile;
    };
    let one = core::slice::from_ref(vma);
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
    // A reserved VMA's fill ends before it plans a run (`fault_ahead::fill`).
    let region = super::fault_ahead::Region {
        end: vma.end.as_u64(),
        reserved: vma.reservation != 0,
        ahead: super::fault_ahead::goes_ahead(vma.flags.bits(), prot.bits(), vma.shm.is_some())
            .then_some(&vma.ahead),
    };
    let anon = Anon { space, flags: page_flags(prot) };
    match super::fault_ahead::fill(&anon, &region, address, permitted(prot, access), absent) {
        super::fault_ahead::Fill::Resolved => FaultOutcome::Resolved,
        super::fault_ahead::Fill::NotFile => FaultOutcome::NotFile,
        super::fault_ahead::Fill::Denied => FaultOutcome::Signal(crate::signal::constants::SIGSEGV),
        super::fault_ahead::Fill::OutOfMemory => out_of_memory(),
    }
}

/// A private anonymous VMA's zero-fill (`fault_ahead::fill`) in `space`,
/// mapping with `flags`: main's lock, frame, install and flush for the
/// faulting page, and frames taken without reclaim for the pages ahead.
struct Anon<'a> {
    space: &'a super::address_space::AddressSpace,
    flags: PageTableFlags,
}

impl super::fault_ahead::ZeroFill for Anon<'_> {
    type Frame = PhysFrame<Size4KiB>;
    type Table<'t>
        = Install<'t>
    where
        Self: 't;

    fn with_table<R>(&self, f: impl FnOnce(&mut Install<'_>) -> R) -> Option<R> {
        let mut tables = self.space.tables();
        let table = tables.table.as_deref_mut()?;
        Some(f(&mut Install { table, flags: self.flags }))
    }

    fn zeroed_frame(&self) -> Option<Self::Frame> {
        let frame = zeroed_frame()?;
        if !self.flags.contains(PageTableFlags::NO_EXECUTE) {
            sync_for_execution([frame]);
        }
        Some(frame)
    }

    fn ahead_headroom(&self) -> u64 {
        super::frame_allocator::fault_ahead_headroom()
    }

    fn ahead_frames(&self, frames: &mut [Option<Self::Frame>]) -> usize {
        super::frame_allocator::allocate_frames_ahead(frames)
    }

    fn zero(&self, frame: Self::Frame) {
        let offset = super::physical_memory_offset();
        // SAFETY: the allocator gave this frame to this fault alone, and the
        // direct map covers it.
        unsafe {
            core::ptr::write_bytes((offset + frame.start_address().as_u64()).as_mut_ptr::<u8>(), 0, 4096);
        }
    }

    fn publish(&self) {
        // SAFETY: a barrier only. x86 orders the stores already.
        #[cfg(target_arch = "aarch64")]
        unsafe {
            core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
        }
    }

    fn free(&self, frame: Self::Frame) {
        let _ = super::frame_allocator::deallocate_leaf_frame(frame);
    }

    fn flush(&self, first: u64, pages: usize) {
        if pages == 1 {
            crate::syscall::memory_common::flush_new_mapping(VirtAddr::new(first));
        } else {
            flush_new_run(first, pages);
        }
    }
}

/// Flush a run of newly mapped pages from `first`: one broadcast with shared
/// barriers on ARM64 (`tlb::flush_pages`), each page on x86, where
/// `flush_new_mapping` drops only this CPU's entry.
fn flush_new_run(first: u64, pages: usize) {
    #[cfg(target_arch = "aarch64")]
    {
        let mut run = [0u64; super::fault_ahead::MAX_RUN];
        let pages = pages.min(run.len());
        for (index, page) in run[..pages].iter_mut().enumerate() {
            *page = first + index as u64 * super::fault_ahead::PAGE;
        }
        super::arch_stub::tlb::flush_pages(&run[..pages]);
    }
    #[cfg(target_arch = "x86_64")]
    for index in 0..pages as u64 {
        crate::syscall::memory_common::flush_new_mapping(VirtAddr::new(first + index * super::fault_ahead::PAGE));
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

/// `reserved_and_absent` for a fault on `space` whose mapping lock the caller
/// holds, taking the page-table lock only when the VMA is reserved. Only an
/// exclusive holder of the mapping lock writes `Vma::reservation`, so it
/// needs no page-table lock to read, and a fault in an unreserved VMA skips
/// that lock pass.
pub(crate) fn reserved_page_absent(
    space: &super::address_space::AddressSpace,
    vmas: &[super::vma::Vma],
    address: u64,
) -> bool {
    covering_vma(vmas, address).is_some_and(|v| v.reservation != 0)
        && space.tables().table.as_deref().is_some_and(|table| table.translate(VirtAddr::new(address)).is_none())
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

/// A frame for a user page that another module fills, allocated here so
/// that the census counts it as user pages (`FrameOwner::of_site`): a
/// private file mapping's copy of a cache page (`file_map`), whose own
/// allocations count as the page cache.
pub(crate) fn user_frame() -> Option<PhysFrame<Size4KiB>> {
    super::frame_allocator::allocate_frame()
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

/// Make frames the kernel zeroed or copied safe to map executable, before
/// an entry that lets a user mapping fetch from them is written: a frame's
/// previous owner may have run code from it, and on ARM64 the instruction
/// cache need not see the kernel's stores. Each frame's data lines are
/// cleaned to the point of unification, then each CPU's instruction cache
/// is invalidated once (`cache::sync_user_page` for one page, as `file_map`
/// does for its executable pages). x86 keeps instruction fetch coherent
/// with stores. The caller holds each frame, so it cannot be freed meanwhile.
pub(crate) fn sync_for_execution(frames: impl IntoIterator<Item = PhysFrame<Size4KiB>>) {
    #[cfg(target_arch = "aarch64")]
    {
        let offset = super::physical_memory_offset().as_u64();
        let mut cleaned = false;
        for frame in frames {
            // SAFETY: the HHDM alias of a frame the caller holds.
            unsafe { crate::arch_impl::aarch64::cache::clean_page_to_pou(offset + frame.start_address().as_u64()) };
            cleaned = true;
        }
        if cleaned {
            crate::arch_impl::aarch64::cache::invalidate_icache_all();
        }
    }
    #[cfg(target_arch = "x86_64")]
    let _ = frames;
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
