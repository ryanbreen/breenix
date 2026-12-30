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

/// The profiling instrument's anonymous fault stages (`profile::anon_mark`,
/// DEV-323(3)). Without the ARM64 `profile` feature the calls are inline and
/// empty.
pub(crate) mod stage {
    pub(crate) const ENTRY: usize = 0;
    pub(crate) const LOCK: usize = 1;
    pub(crate) const LOOKUP: usize = 2;
    pub(crate) const CHECK: usize = 3;
    pub(crate) const ALLOC: usize = 4;
    pub(crate) const ZERO: usize = 5;
    pub(crate) const INSTALL: usize = 6;
    pub(crate) const TABLE: usize = 7;
    pub(crate) const TLB: usize = 8;
    pub(crate) const RELEASE: usize = 9;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    const PAGES: usize = 11;

    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    const _: () = {
        use crate::profile as p;
        assert!(ENTRY == p::ANON_ENTRY && LOCK == p::ANON_LOCK && LOOKUP == p::ANON_LOOKUP);
        assert!(CHECK == p::ANON_CHECK && ALLOC == p::ANON_ALLOC && ZERO == p::ANON_ZERO);
        assert!(INSTALL == p::ANON_INSTALL && TABLE == p::ANON_TABLE && TLB == p::ANON_TLB);
        assert!(RELEASE == p::ANON_RELEASE && PAGES == p::ANON_PAGES);
    };

    /// Charge the time since the last mark to `stage`.
    #[inline(always)]
    pub(crate) fn mark(stage: usize) {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        crate::profile::anon_mark(stage);
        #[cfg(not(all(target_arch = "aarch64", feature = "profile")))]
        let _ = stage;
    }

    /// Count `count` pages mapped.
    #[inline(always)]
    pub(crate) fn pages(count: usize) {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        crate::profile::anon_count(PAGES, count as u64);
        #[cfg(not(all(target_arch = "aarch64", feature = "profile")))]
        let _ = count;
    }
}

/// Resolve a first touch of a private anonymous or shared-memory VMA of
/// `space`, whose mapping lock the caller holds shared
/// (`AddressSpace::fault_mapping`, E2.8), so the VMA cannot change meanwhile.
/// The frame is allocated and zeroed under the mapping lock alone and
/// installed under the page-table lock only if the page is still absent
/// (`install_absent`): another fault on the same page may have installed it
/// first. A private anonymous fault that continues its VMA's last run, up or
/// down, maps the pages on from it too (`fault_ahead`). No PROCESS_MANAGER, and
/// no sleep: the signal of an access that cannot complete is the caller's to
/// raise. A fault taken on an absent entry (`absent`) whose page another
/// fault has mapped since runs again (`fault_ahead::fill`). No page outside
/// `clear` is looked at: one can be in swap.
pub(crate) fn handle_fault(
    space: &super::address_space::AddressSpace,
    mapping: &super::address_space::Mapping,
    address: u64,
    access: Access,
    absent: bool,
    clear: core::ops::Range<u64>,
) -> FaultOutcome {
    let Some(vma) = mapping.vmas.find(address) else {
        return FaultOutcome::NotFile;
    };
    let one = core::slice::from_ref(vma);
    if let Some((object, offset, prot)) = crate::ipc::shmem::population_snapshot(Some(vma), address) {
        let prepared = if permitted(prot, access) {
            object.ensure_page(offset)
        } else {
            Ok(())
        };
        let mut tables = space.tables();
        let Some(table) = tables.table.as_deref_mut() else {
            return FaultOutcome::NotFile;
        };
        if reserved_and_absent(table, Some(vma), address) {
            return FaultOutcome::Moving;
        }
        if permitted(prot, access) && prepared == Err(crate::syscall::errno::ENOMEM as u64) {
            return out_of_memory();
        }
        return resolve_shm_page(table, one, address, access);
    }
    let Some(prot) = anonymous_protection(vma) else {
        // mremap grew a shared mapping past the pages it was made with, which
        // is SIGBUS, as past the end of a file.
        if absent
            && vma.backing.is_none()
            && vma.flags.contains(MmapFlags::SHARED)
            && permitted(vma.prot, access)
            && space.tables().table.as_deref().is_some_and(|table| {
                table.leaf_under_mapping_lock(Page::containing_address(VirtAddr::new(address))).is_none()
            })
        {
            return FaultOutcome::Signal(crate::signal::constants::SIGBUS);
        }
        return FaultOutcome::NotFile;
    };
    stage::mark(stage::LOOKUP);
    // A reserved VMA's fill ends before it plans a run (`fault_ahead::fill`).
    let region = super::fault_ahead::Region {
        range: vma.start.as_u64().max(clear.start)..vma.end.as_u64().min(clear.end),
        reserved: vma.reservation != 0,
        ahead: super::fault_ahead::goes_ahead(vma.flags.bits(), prot.bits(), vma.shm.is_some())
            .then_some(&vma.ahead),
    };
    let anon = Anon { space, flags: page_flags(prot) };
    let filled = super::fault_ahead::fill(&anon, &region, address, permitted(prot, access), absent);
    stage::mark(stage::RELEASE);
    match filled {
        super::fault_ahead::Fill::Resolved => FaultOutcome::Resolved,
        super::fault_ahead::Fill::Reserved => FaultOutcome::Moving,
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
        stage::mark(stage::CHECK);
        let frame = super::frame_allocator::allocate_frame()?;
        stage::mark(stage::ALLOC);
        zero_frame(frame);
        if !self.flags.contains(PageTableFlags::NO_EXECUTE) {
            sync_for_execution([frame]);
        }
        stage::mark(stage::ZERO);
        Some(frame)
    }

    fn ahead_headroom(&self) -> u64 {
        super::frame_allocator::fault_ahead_headroom()
    }

    fn ahead_frames(&self, frames: &mut [Option<Self::Frame>]) -> usize {
        let taken = super::frame_allocator::allocate_frames_ahead(frames);
        stage::mark(stage::ALLOC);
        taken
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
        order_frame_stores();
        stage::mark(stage::ZERO);
    }

    fn free(&self, frame: Self::Frame) {
        let _ = super::frame_allocator::deallocate_leaf_frame(frame);
    }

    fn flush(&self, first: u64, pages: usize) {
        stage::mark(stage::INSTALL);
        publish_new_entries(first, pages);
        stage::mark(stage::TLB);
        stage::pages(pages);
    }
}

/// Order the stores that filled a frame before the page-table write that maps
/// it. x86 orders them already.
pub(crate) fn order_frame_stores() {
    // SAFETY: a barrier only.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
    }
}

/// Make the entries of `pages` pages from `first`, each just installed over
/// an invalid descriptor (`install_absent`), visible to the access that
/// faulted (DEV-323(3)).
///
/// ARM64: the Arm ARM ("Translation Lookaside Buffers") permits a TLB to
/// cache only translations that do not generate a Translation, Address size
/// or Access flag fault, so the invalid descriptor each entry replaced was
/// held in no TLB and walk cache, and a broadcast invalidation has no entry
/// of the page to drop. `dsb ishst` orders the descriptor stores before the table walks
/// of the CPUs in the inner shareable domain, and `isb` synchronizes this CPU,
/// the barriers the copy-on-write break uses to publish its new entry
/// (`resolve_cow_write`). A walk that runs before the store is seen takes a
/// Translation fault again, which `fault_ahead::fill` finds mapped and
/// resolves (`absent`). A translation of an earlier mapping of the page is
/// already gone: each ARM64 path that clears a user leaf invalidates it
/// before it releases the page-table lock or the exclusive mapping lock
/// (`LeafBatch`, `ReleasedLeaf::flush`), and a fault installs holding the
/// mapping lock shared and the page-table lock. Main broadcast `tlbi vaae1is` for each
/// page and waited with `dsb ish`: 242 to 366 ns of a single-page fault's
/// 619 to 762 ns on the profile kernel (desc-attr-before-b5e91f5fc, three
/// samples).
///
/// x86_64: nothing (DEV-338(2)d). The Intel SDM (Vol. 3A, 4.10.4.3,
/// "Optional Invalidation") says: "If a paging-structure entry is modified to
/// change the P flag from 0 to 1, no invalidation is necessary. This is
/// because no TLB entry or paging-structure cache entry is created with
/// information from a paging-structure entry in which the P flag is 0." Each
/// entry here, the leaf and any table `prepare_user_range` added on the way
/// to it, replaced one whose P flag was 0, so no CPU holds a translation or a
/// paging-structure cache entry made from it. A translation of an earlier
/// mapping of the page is already gone: each x86 path that clears a user
/// leaf invalidates it on every CPU that may hold it (`tlb::flush_user_page`
/// and `flush_user_pages`, this CPU's `invlpg` included) before the page
/// can be mapped again, and the `invlpg` this replaces reached this CPU only.
/// The faulting access is retried after the exception's `iret`, which is
/// serializing, so it walks the tables with the new entry in them; another
/// CPU's walk that misses the store takes a page fault, which
/// `fault_ahead::fill` finds mapped and resolves (`absent`). Main ran one
/// `invlpg` per page published.
/// claim-lint:ok: Intel SDM Vol. 3A 4.10.4.3 (quoted above); tests/anon_new_entry_publish_structure.rs pins the x86 body.
#[cfg(target_arch = "aarch64")]
pub(crate) fn publish_new_entries(_first: u64, _pages: usize) {
    // SAFETY: barriers only.
    unsafe {
        core::arch::asm!("dsb ishst", "isb", options(nostack, preserves_flags));
    }
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn publish_new_entries(_first: u64, _pages: usize) {
    // No invalidation: each entry replaced one whose P flag was 0 (above).
}

/// A process page table as `install_absent` sees it, mapping with `flags`.
struct Install<'a> {
    table: &'a mut super::process_memory::ProcessPageTable,
    flags: PageTableFlags,
}

impl super::address_space::PageInstall for Install<'_> {
    type Frame = PhysFrame<Size4KiB>;

    /// The fault installs under the mapping lock shared, which excludes a
    /// fork's copy, so it reads without the copy wait
    /// (`leaf_under_mapping_lock`).
    fn mapped(&self, address: u64) -> bool {
        self.table.leaf_under_mapping_lock(Page::containing_address(VirtAddr::new(address))).is_some()
    }

    fn install(&mut self, address: u64, frame: Self::Frame) -> Result<(), Self::Frame> {
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
        // The process's page, though a PROT_NONE one has no user access.
        self.table.map_page_as(page, frame, self.flags, true).map_err(|_| frame)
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
    vma: Option<&super::vma::Vma>,
    address: u64,
) -> bool {
    vma.is_some_and(|v| v.reservation != 0)
        && space.tables().table.as_deref().is_some_and(|table| reserved_and_absent(table, vma, address))
}

/// Whether `address` lies in a VMA whose pages `map_prepared_frames` is still
/// installing, in a page it has not installed yet: the access is retried until
/// it has. The caller holds the mapping lock (a fault shared, a populating
/// madvise exclusive), which excludes a fork's copy, so the lookup skips
/// the copy wait (`leaf_under_mapping_lock`).
pub(crate) fn reserved_and_absent(
    table: &super::process_memory::ProcessPageTable,
    vma: Option<&super::vma::Vma>,
    address: u64,
) -> bool {
    vma.is_some_and(|v| v.reservation != 0)
        && table.leaf_under_mapping_lock(Page::containing_address(VirtAddr::new(address))).is_none()
}

fn anonymous_protection(vma: &super::vma::Vma) -> Option<Protection> {
    (vma.flags.contains(MmapFlags::ANONYMOUS) && vma.flags.contains(MmapFlags::PRIVATE))
        .then_some(vma.prot)
}

pub(crate) use crate::ipc::shmem::resolve_page as resolve_shm_page;

pub(crate) fn permitted(prot: Protection, access: Access) -> bool {
    match access {
        Access::Read => prot.contains(Protection::READ) || prot.contains(Protection::WRITE),
        Access::Write => prot.contains(Protection::WRITE),
        Access::Execute => prot.contains(Protection::EXEC),
        Access::Any => true,
    }
}

/// A frame for a user page that another module fills, allocated here so
/// that the census counts it as user pages (`FrameOwner::of_site`): a
/// private file mapping's copy of a cache page (`file_map`), whose own
/// allocations count as the page cache.
pub(crate) fn user_frame() -> Option<PhysFrame<Size4KiB>> {
    super::frame_allocator::allocate_frame()
}

/// Clear `frame`, which the caller alone holds, and order the stores before
/// the page-table write that maps it.
fn zero_frame(frame: PhysFrame<Size4KiB>) {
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

/// No frame for the page: counted in `/proc/breenix/kmem`. The fault waits for
/// memory (`FaultWaits::for_memory`).
pub(super) fn out_of_memory() -> FaultOutcome {
    super::kmem::note_fault_out_of_memory();
    FaultOutcome::OutOfMemory
}
