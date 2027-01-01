//! Memory residency, locking and advice for the calling thread's address
//! space, under its mapping lock (E2.8), not PROCESS_MANAGER.
use super::errno::{EAGAIN, EINVAL, EIO, ENOMEM, EPERM};
use super::memory_common::PAGE_SIZE;
use super::SyscallResult;
#[cfg(target_arch = "aarch64")]
use crate::memory::arch_stub::{Page, PageTableFlags, Size4KiB, VirtAddr};
use crate::memory::locked::MemoryLocks;
use crate::memory::vma::MmapFlags;
#[cfg(target_arch = "x86_64")]
use x86_64::{
    structures::paging::{Page, PageTableFlags, Size4KiB},
    VirtAddr,
};

/// The address space the calling thread runs on (E2.8): no PROCESS_MANAGER.
fn current_space() -> Result<alloc::sync::Arc<crate::memory::address_space::AddressSpace>, u64> {
    crate::memory::address_space::current().ok_or(ENOMEM as u64)
}

fn result(value: Result<(), u64>) -> SyscallResult {
    match value {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

fn range(addr: u64, length: u64, aligned: bool) -> Result<(u64, u64), u64> {
    if aligned && addr & (PAGE_SIZE - 1) != 0 {
        return Err(EINVAL as u64);
    }
    let start = addr & !(PAGE_SIZE - 1);
    let end = addr
        .checked_add(length)
        .and_then(|end| end.checked_add(PAGE_SIZE - 1))
        .map(|end| end & !(PAGE_SIZE - 1))
        .ok_or(EINVAL as u64)?;
    if end > crate::memory::layout::USER_STACK_REGION_END {
        return Err(ENOMEM as u64);
    }
    Ok((start, if length == 0 { start } else { end }))
}

/// VMA reservations count as mapped even before their first touch; elsewhere
/// only present user leaves count. Do not resurrect holes in an ELF or heap.
/// The mapping lock is held, so leaves are read without waiting for a fork's
/// copy (`ProcessPageTable::leaf_under_mapping_lock`).
fn covered(space_mut: &crate::memory::address_space::SpaceMut<'_>, start: u64, end: u64) -> bool {
    let mut cursor = start;
    while cursor < end {
        if let Some(vma) = space_mut.mapping.vma_at(cursor)
        {
            cursor = end.min(vma.end.as_u64());
        } else {
            let page = Page::<Size4KiB>::containing_address(VirtAddr::new(cursor));
            if !space_mut.tables.table
                .as_ref()
                .and_then(|t| t.leaf_under_mapping_lock(page))
                .is_some_and(|(_, flags)| flags.contains(PageTableFlags::USER_ACCESSIBLE))
            {
                return false;
            }
            cursor += PAGE_SIZE;
        }
    }
    true
}

/// RLIMIT_MEMLOCK for `additional` locked bytes. `privileged` is the
/// effective-root exemption (the kernel's CAP_IPC_LOCK equivalent). Locks are
/// independent of RLIMIT_AS and RLIMIT_DATA and charged in whole pages, once
/// per VA. Page-table lock held (the lock records live under it).
pub(crate) fn check_limit(
    privileged: bool,
    limits: &crate::process::limits::Limits,
    locks: &crate::memory::locked::MemoryLocks,
    additional: u64,
) -> Result<(), u64> {
    if privileged {
        return Ok(());
    }
    let raw_limit = limits.get(crate::process::limits::MEMLOCK).soft;
    if raw_limit == 0 {
        return Err(EPERM as u64);
    }
    if locks.bytes().saturating_add(additional) > (raw_limit & !(PAGE_SIZE - 1)) {
        return Err(ENOMEM as u64);
    }
    Ok(())
}

/// Prepare bookkeeping before mapping new pages, with the mapping lock and the
/// page-table lock held; the resident frames themselves are unswappable.
/// Called by brk.
pub(crate) fn prepare_future(
    privileged: bool,
    mapping: &crate::memory::address_space::Mapping,
    tables: &mut crate::memory::address_space::Tables,
    bytes: u64,
) -> Result<(), u64> {
    if tables.memory_locks.future {
        check_limit(privileged, mapping.caller_limits(), &tables.memory_locks, bytes)?;
        tables.memory_locks.reserve_split()?;
    }
    Ok(())
}

/// `prepare_future` for a new mapping with `flags`, which MAP_LOCKED locks too:
/// locking more than RLIMIT_MEMLOCK allows is EAGAIN, as mmap(2) gives it, but EPERM
/// for MAP_LOCKED where nothing may be locked, and no room to record the lock is ENOMEM.
pub(crate) fn prepare_future_mapping(
    privileged: bool,
    mapping: &crate::memory::address_space::Mapping,
    tables: &mut crate::memory::address_space::Tables,
    flags: MmapFlags,
    bytes: u64,
) -> Result<(), u64> {
    if tables.memory_locks.of_new(flags.contains(MmapFlags::LOCKED)).is_some() {
        check_limit(privileged, mapping.caller_limits(), &tables.memory_locks, bytes).map_err(|errno| {
            if errno == EPERM as u64 && flags.contains(MmapFlags::LOCKED) { errno } else { EAGAIN as u64 }
        })?;
        tables.memory_locks.reserve_split()?;
    }
    Ok(())
}

/// Lock the new mapping `[start, end)` as its `flags` and mlockall(MCL_FUTURE) have it,
/// where `prepare_future_mapping` has made room. True when it is to be present now.
pub(crate) fn record_mapping(
    tables: &mut crate::memory::address_space::Tables, flags: MmapFlags, start: u64, end: u64,
) -> bool {
    let Some(on_fault) = tables.memory_locks.of_new(flags.contains(MmapFlags::LOCKED)) else { return false };
    tables.memory_locks.insert_reserved_as(start, end, on_fault).expect("reserved memory lock interval");
    !on_fault
}

pub(crate) fn record_future(tables: &mut crate::memory::address_space::Tables, start: u64, end: u64) {
    if tables.memory_locks.future && start < end {
        // prepare_future reserved the single insertion, under the same lock.
        tables
            .memory_locks
            .insert_future(start, end)
            .expect("reserved memory lock interval");
    }
}

// Own a prepared frame until publication or a racing mapping makes it redundant.
struct OwnedPopulationFrame {
    #[cfg(target_arch = "aarch64")]
    frame: crate::memory::arch_stub::PhysFrame<Size4KiB>,
    #[cfg(target_arch = "x86_64")]
    frame: x86_64::structures::paging::PhysFrame<Size4KiB>,
}

impl OwnedPopulationFrame {
    fn new() -> Option<Self> {
        let frame = crate::memory::frame_allocator::allocate_frame()?;
        let offset = crate::memory::physical_memory_offset().as_u64();
        // SAFETY: an exclusively owned frame through the kernel direct map.
        unsafe {
            core::ptr::write_bytes(
                (offset + frame.start_address().as_u64()) as *mut u8,
                0,
                PAGE_SIZE as usize,
            );
            #[cfg(target_arch = "aarch64")]
            core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
        }
        Some(Self { frame })
    }

    fn publish(self) {
        core::mem::forget(self);
    }
}

impl Drop for OwnedPopulationFrame {
    fn drop(&mut self) {
        crate::memory::frame_allocator::deallocate_frame(self.frame);
    }
}

enum Population {
    Resident,
    Retry,
    Anonymous,
    Swapped,
    /// The page is absent, and its mapping, which ends here, allows no access.
    Inaccessible(u64),
}

// The anonymous leaf frame is prepared outside the locks and revalidated on publication.
fn populate_page(
    space_mut: &mut crate::memory::address_space::SpaceMut<'_>,
    address: u64,
    prepared: &mut Option<OwnedPopulationFrame>,
) -> Result<Population, u64> {
    if let Some(result) = crate::ipc::shmem::populate_page(space_mut, address) {
        return result.map(|resident| if resident { Population::Resident } else { Population::Retry });
    }
    let table = space_mut.tables.table.as_deref_mut().ok_or(ENOMEM as u64)?;
    let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
    let vma = space_mut.mapping.vma_at(address);
    let private_write = vma.is_some_and(|v| {
        v.flags.contains(MmapFlags::PRIVATE)
            && v.prot.contains(crate::memory::vma::Protection::WRITE)
    });
    // The mapping lock is held exclusive, so no fork copies the table and
    // the lookups skip the copy wait (`leaf_under_mapping_lock`).
    if let Some((_, flags)) = table.leaf_under_mapping_lock(page) {
        if private_write
            && crate::memory::process_memory::is_cow_page(flags)
            && !table.resolve_cow_write(address, crate::memory::address_space::current_pid())
        {
            return Err(ENOMEM as u64);
        }
        return Ok(Population::Resident);
    }
    if table.swapped.get(address).is_some() {
        return Ok(Population::Swapped);
    }
    // A page mmap is still installing is left to it.
    if crate::memory::anon_map::reserved_and_absent(table, vma, address) {
        return Ok(Population::Retry);
    }
    let vma = vma.ok_or(ENOMEM as u64)?;
    // No access could make this page present, and a leaf without user access
    // has no custody record, which a later munmap would refuse.
    if vma.prot == crate::memory::vma::Protection::NONE {
        return Ok(Population::Inaccessible(vma.end.as_u64()));
    }
    if vma.backing.is_some() {
        use crate::memory::file_map::{Access, FaultOutcome};
        // A page of a shared mapping is dirty only once something is stored.
        let access = if private_write {
            Access::Write
        } else if vma.prot.contains(crate::memory::vma::Protection::READ)
            || vma.prot.contains(crate::memory::vma::Protection::WRITE)
        {
            Access::Read
        } else {
            Access::Execute
        };
        match crate::memory::file_map::resolve_page(table, Some(vma), address, access) {
            FaultOutcome::Resolved => {}
            FaultOutcome::Again | FaultOutcome::Moving => return Ok(Population::Retry),
            _ => return Err(ENOMEM as u64),
        }
        let Some((_, flags)) = table.leaf_under_mapping_lock(page) else {
            return Ok(Population::Retry);
        };
        if private_write
            && crate::memory::process_memory::is_cow_page(flags)
            && !table.resolve_cow_write(address, crate::memory::address_space::current_pid())
        {
            return Err(ENOMEM as u64);
        }
        return Ok(Population::Resident);
    }
    // Past the pages that a shared mapping was made with (mremap).
    if vma.flags.contains(MmapFlags::SHARED) {
        return Err(ENOMEM as u64);
    }
    let Some(frame) = prepared.as_ref() else {
        return Ok(Population::Anonymous);
    };
    let flags = crate::memory::anon_map::page_flags(vma.prot);
    if !flags.contains(PageTableFlags::NO_EXECUTE) {
        crate::memory::anon_map::sync_for_execution([frame.frame]);
    }
    table
        .map_page(page, frame.frame, flags)
        .map_err(|_| ENOMEM as u64)?;
    prepared.take().expect("prepared anonymous frame").publish();
    super::memory_common::flush_new_mapping(page.start_address());
    Ok(Population::Resident)
}

/// Make the pages of `[start, end)` present. ENOMEM when one cannot be, after
/// the rest where only its mapping's protection is in the way.
pub(crate) fn populate(start: u64, end: u64) -> Result<(), u64> {
    let mut address = start;
    let mut populated = Ok(());
    'pages: while address < end {
        let mut prepared = None;
        // An absent page of a file mapping fills first, with no VM lock held
        // (docs/plans/e3-page-cache.md 9.1, E3-11).
        crate::memory::file_map::prefill_for_population(address)?;
        loop {
            crate::ipc::shmem::prepare_population(address)?;
            let outcome = {
                let space = current_space()?;
                let space_mut = &mut space.change_current();
                if !covered(space_mut, address, address + PAGE_SIZE) {
                    return Err(ENOMEM as u64);
                }
                populate_page(space_mut, address, &mut prepared)?
            };
            match outcome {
                Population::Resident => break,
                Population::Anonymous => {
                    prepared = Some(OwnedPopulationFrame::new().ok_or(ENOMEM as u64)?);
                }
                Population::Swapped => {
                    crate::memory::swap::bring_back(address).map_err(|error| error.errno())?;
                }
                Population::Inaccessible(next) => {
                    populated = Err(ENOMEM as u64);
                    address = next;
                    continue 'pages;
                }
                // Another thread installs the page, or changes the size of what is
                // behind it.
                Population::Retry => crate::memory::fault_wait::wait_to_populate(&*current_space()?, address)?,
            }
        }
        address += PAGE_SIZE;
    }
    populated
}

/// mlock2(2), and with no flags mlock(2).
pub fn sys_mlock2(addr: u64, length: u64, flags: u32) -> SyscallResult {
    /// Lock each page once something uses it.
    const ONFAULT: u32 = 1;
    let on_fault = flags & ONFAULT != 0;
    result((|| {
        if flags & !ONFAULT != 0 {
            return Err(EINVAL as u64);
        }
        let (start, end) = range(addr, length, false)?;
        {
            let space = current_space()?;
            let p = &mut space.change_current();
            check_limit(p.privileged, p.mapping.caller_limits(), &p.tables.memory_locks, p.tables.memory_locks.additional(start, end))?;
            if !covered(p, start, end) {
                return Err(ENOMEM as u64);
            }
            p.tables.memory_locks.insert_as(start, end, on_fault)?;
        }
        if on_fault {
            return Ok(());
        }
        // On OOM Linux may have locked only part of the range; keep the
        // reservation until munlock rather than exposing resident pages to discard.
        populate(start, end)
    })())
}

pub fn sys_munlock(addr: u64, length: u64) -> SyscallResult {
    result((|| {
        let (start, end) = range(addr, length, false)?;
        let space = current_space()?;
        let p = &mut space.change_current();
        if !covered(p, start, end) {
            return Err(ENOMEM as u64);
        }
        p.tables.memory_locks.reserve_split()?;
        p.tables.memory_locks.remove(start, end);
        Ok(())
    })())
}

pub fn sys_mlockall(flags: u64) -> SyscallResult {
    const CURRENT: u64 = 1;
    const FUTURE: u64 = 2;
    const ONFAULT: u64 = 4;
    let flags = u64::from(flags as u32);
    if flags & !(CURRENT | FUTURE | ONFAULT) != 0 || flags & (CURRENT | FUTURE) == 0 {
        return SyscallResult::Err(EINVAL as u64);
    }
    let on_fault = flags & ONFAULT != 0;
    result((|| {
        let ranges = {
            let space = current_space()?;
            let p = &mut space.change_current();
            let mut locks = MemoryLocks::default();
            if flags & CURRENT != 0 {
                for &(start, end, _) in &p.tables.memory_locks.ranges {
                    locks.insert_as(start, end, on_fault)?;
                }
                for vma in p.mapping.vmas.iter() {
                    locks.insert_as(vma.start.as_u64(), vma.end.as_u64(), on_fault)?;
                }
                let mut failure = None;
                p.tables.table
                    .as_deref()
                    .ok_or(ENOMEM as u64)?
                    .walk_mapped_pages(|address, _, f| {
                        if failure.is_none() && f.contains(PageTableFlags::USER_ACCESSIBLE) {
                            let start = address.as_u64();
                            failure = locks.insert_as(start, start + PAGE_SIZE, on_fault).err();
                        }
                    })
                    .map_err(|_| ENOMEM as u64)?;
                if let Some(errno) = failure {
                    return Err(errno);
                }
                check_limit(p.privileged, p.mapping.caller_limits(), &p.tables.memory_locks, locks.bytes().saturating_sub(p.tables.memory_locks.bytes()))?;
            } else {
                check_limit(p.privileged, p.mapping.caller_limits(), &p.tables.memory_locks, 0)?;
                for &(start, end, on_fault) in &p.tables.memory_locks.ranges {
                    locks.insert_as(start, end, on_fault)?;
                }
            }
            let mut ranges = alloc::vec::Vec::new();
            if flags & CURRENT != 0 && !on_fault {
                ranges
                    .try_reserve_exact(locks.ranges.len())
                    .map_err(|_| ENOMEM as u64)?;
                ranges.extend_from_slice(&locks.ranges);
            }
            locks.reserve_split()?;
            locks.future = flags & FUTURE != 0;
            locks.onfault = on_fault;
            p.tables.memory_locks = locks;
            ranges
        };
        for (start, end, _) in ranges {
            // mlockall installs policy even when a mapping cannot be populated.
            let _ = populate(start, end);
        }
        Ok(())
    })())
}

pub fn sys_munlockall() -> SyscallResult {
    result((|| {
        let space = current_space()?;
        let p = &mut space.change_current();
        p.tables.memory_locks.clear();
        Ok(())
    })())
}

/// Which pass of MADV_DONTNEED `dontneed_pass` makes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// Refuse a hole (ENOMEM) or a locked page (EINVAL), and copy each shared
    /// copy-on-write page a discard would clear, which keeps its contents.
    Check,
    /// Discard: unmap private anonymous pages and clear the pages outside any
    /// VMA.
    Discard,
}

/// Pages `discard_anonymous` gives back, and page-table entries it reads, in
/// one hold of the mapping lock.
const DISCARD_PAGES: usize = 64;
const DISCARD_STEPS: usize = 1024;

/// Give back the pages of `[from, end)`, a part of a private anonymous
/// mapping, that are in memory or in swap. It passes over the others by the
/// page tables they do not have, so a large mapping of which little was ever
/// touched, as a thread's stack, costs what was touched. Returns where to go
/// on: every page before that is given back, and no later hold may look at one
/// again, since another thread may have written to it by then.
fn discard_anonymous(
    table: &mut crate::memory::process_memory::ProcessPageTable,
    from: u64,
    end: u64,
    leaves: &mut crate::memory::process_memory::LeafBatch,
) -> Result<u64, u64> {
    // Not past the last page in swap that this hold can give back.
    let mut limit = from;
    for _ in 0..DISCARD_PAGES {
        let Some((page_start, _)) = table.swapped.next(limit, end) else {
            limit = end;
            break;
        };
        limit = page_start + PAGE_SIZE;
    }
    let mut steps = DISCARD_STEPS;
    let mut cursor = from;
    for _ in 0..DISCARD_PAGES {
        match table.next_mapped_page_in_steps(cursor, limit, &mut steps) {
            Ok(page) => {
                leaves.push(table.unmap_page_deferred(page).map_err(|_| ENOMEM as u64)?);
                cursor = page.start_address().as_u64() + PAGE_SIZE;
            }
            Err(next) => {
                cursor = next.min(limit);
                break;
            }
        }
    }
    let mut swapped = from;
    while let Some((page_start, _)) = table.swapped.next(swapped, cursor) {
        if let Some(entry) = table.swapped.remove(page_start) {
            crate::memory::swap::release(entry);
        }
        swapped = page_start + PAGE_SIZE;
    }
    Ok(cursor)
}

/// One pass of MADV_DONTNEED over `[start, end)`. A mapping is checked as a
/// whole, and pages are given back in several holds of the mapping lock
/// (`discard_anonymous`). The check pass changes no contents, so a refusal there
/// leaves the range as it was. Between the passes another thread may change
/// the range; the discard pass then treats a page no longer mapped as unmapped
/// after this call, and discards a page locked since, as if the lock came
/// after. A page outside any VMA that a fork shared again since the check is
/// copied once more, and only that copy's refusal can return ENOMEM after an
/// earlier batch was discarded.
fn dontneed_pass(start: u64, end: u64, pass: Pass) -> Result<(), u64> {
    let mut cursor = start;
    while cursor < end {
        let space = current_space()?;
        let p = &mut space.change_current();
        let stop = end.min(cursor.saturating_add(DISCARD_PAGES as u64 * PAGE_SIZE));
        let mut leaves = crate::memory::process_memory::LeafBatch::new();
        while cursor < stop {
            if let Some(vma) = p.mapping.vma_at(cursor) {
                let part_end = end.min(vma.end.as_u64());
                let anonymous =
                    vma.flags.contains(MmapFlags::ANONYMOUS) && vma.flags.contains(MmapFlags::PRIVATE);
                if pass == Pass::Check && p.tables.memory_locks.overlaps(cursor, part_end) {
                    return Err(EINVAL as u64);
                }
                if pass == Pass::Check || !anonymous {
                    cursor = part_end;
                    continue;
                }
                let table = p.tables.table.as_deref_mut().ok_or(ENOMEM as u64)?;
                cursor = discard_anonymous(table, cursor, part_end, &mut leaves)?;
                break;
            }
            // Heap, stack and writable ELF leaves lack faultable VMAs. Keep
            // their mapping and clear their bytes in private custody. A page
            // that is not there, or that no user may reach, is a hole.
            // Mapping lock exclusive, so no fork copies the table: the lookups
            // below skip the copy wait (`leaf_under_mapping_lock`).
            let page_start = cursor;
            cursor += PAGE_SIZE;
            let page = Page::<Size4KiB>::containing_address(VirtAddr::new(page_start));
            let locked = p.tables.memory_locks.overlaps(page_start, page_start + PAGE_SIZE);
            let table = p.tables.table.as_deref_mut().ok_or(ENOMEM as u64)?;
            let leaf = table.leaf_under_mapping_lock(page);
            let Some((_, flags)) = leaf.filter(|(_, flags)| flags.contains(PageTableFlags::USER_ACCESSIBLE)) else {
                if pass == Pass::Check {
                    return Err(ENOMEM as u64);
                }
                continue;
            };
            if pass == Pass::Check && locked {
                return Err(EINVAL as u64);
            }
            let cow = crate::memory::process_memory::is_cow_page(flags);
            if !flags.contains(PageTableFlags::WRITABLE) && !cow {
                continue;
            }
            if cow && !table.resolve_cow_write(page_start, crate::memory::address_space::current_pid()) {
                return Err(ENOMEM as u64);
            }
            if pass == Pass::Discard {
                let (frame, _) = table.leaf_under_mapping_lock(page).ok_or(ENOMEM as u64)?;
                let offset = crate::memory::physical_memory_offset().as_u64();
                // SAFETY: the leaf has exclusive writable custody under the page-table lock.
                unsafe {
                    core::ptr::write_bytes(
                        (offset + frame.start_address().as_u64()) as *mut u8,
                        0,
                        PAGE_SIZE as usize,
                    );
                }
            }
        }
        leaves.finish();
    }
    Ok(())
}

/// madvise(2) MADV_PAGEOUT, from the Rust libc crate.
const MADV_PAGEOUT: u64 = 21;
/// No signal writes a core file here, so these two have nothing to change.
const MADV_DONTDUMP: u64 = 16;
const MADV_DODUMP: u64 = 17;

/// MADV_PAGEOUT for the shared file mappings in the range: ask for the
/// writeback of their dirty pages, as msync(MS_ASYNC) does. EINVAL when one has
/// a locked page. One mapping at a time, as the request wakes the filesystem's
/// worker and is made with no VM lock held.
fn write_back_files(start: u64, end: u64) -> Result<(), u64> {
    let space = current_space()?;
    let mut cursor = start;
    loop {
        let found = {
            let mapping = space.read();
            let mut next = mapping.vmas.first_overlap(cursor);
            loop {
                let Some(id) = next else { break None };
                let vma = mapping.vmas.get(id);
                let from = cursor.max(vma.start.as_u64());
                if from >= end {
                    break None;
                }
                cursor = end.min(vma.end.as_u64());
                next = mapping.vmas.higher(id);
                let Some(file) = vma.backing.as_ref().filter(|_| vma.flags.bits() & 3 != MmapFlags::PRIVATE.bits()) else {
                    continue;
                };
                if space.tables().memory_locks.overlaps(from, cursor) {
                    return Err(EINVAL as u64);
                }
                break Some(file.sync_range(from, cursor).map_err(|_| EIO as u64)?);
            }
        };
        let Some((file, first, last)) = found else { return Ok(()) };
        if file.map.dirty_indexes(first, last).next().is_some() {
            file.map.request_writeback();
        }
    }
}

pub fn sys_madvise(addr: u64, length: u64, advice: u64) -> SyscallResult {
    let advice = u64::from(advice as u32);
    if !matches!(advice, 0..=4 | 8..=11 | MADV_DONTDUMP | MADV_DODUMP | MADV_PAGEOUT) {
        return SyscallResult::Err(EINVAL as u64);
    }
    result((|| {
        let (start, end) = range(addr, length, true)?;
        if advice != 4 {
            // Advice that changes no memory only checks the range is mapped.
            // MADV_PAGEOUT applies to the parts that are, and then says that
            // some were not (madvise(2), "Linux notes").
            let mut gap = false;
            let mut cursor = start;
            while cursor < end {
                let space = current_space()?;
                let p = &mut space.change_current();
                let stop = end.min(cursor.saturating_add(64 * PAGE_SIZE));
                if !covered(p, cursor, stop) {
                    gap = true;
                    break;
                }
                cursor = stop;
            }
            if advice == MADV_PAGEOUT {
                write_back_files(start, end)?;
                crate::memory::swap::page_out_current(start..end)?;
            }
            return if gap { Err(ENOMEM as u64) } else { Ok(()) };
        }
        // MADV_DONTNEED refuses before it discards anything.
        dontneed_pass(start, end, Pass::Check)?;
        dontneed_pass(start, end, Pass::Discard)
    })())
}

pub fn sys_mincore(addr: u64, length: u64, vector: u64) -> SyscallResult {
    result((|| {
        let (start, end) = range(addr, length, true)?;
        // One output page on the stack; each query holds the mapping lock for one input page.
        let mut bytes = [0u8; PAGE_SIZE as usize];
        let mut cursor = start;
        let mut written = 0u64;
        while cursor < end {
            let count = ((end - cursor) / PAGE_SIZE).min(PAGE_SIZE) as usize;
            for byte in &mut bytes[..count] {
                let space = current_space()?;
                let p = &mut space.change_current();
                if !covered(p, cursor, cursor + PAGE_SIZE) {
                    return Err(ENOMEM as u64);
                }
                let table = p.tables.table.as_deref().ok_or(ENOMEM as u64)?;
                // User leaves are 4 KiB and installed present, so a leaf here
                // is a translation; read under the mapping lock, without
                // waiting for a fork's copy.
                let page = Page::<Size4KiB>::containing_address(VirtAddr::new(cursor));
                let resident = table.leaf_under_mapping_lock(page).is_some()
                    || p.mapping.vmas
                        .iter()
                        .find(|v| v.contains(VirtAddr::new(cursor)))
                        .and_then(|v| v.backing.as_ref())
                        .is_some_and(|b| b.resident(cursor));
                *byte = u8::from(resident);
                cursor += PAGE_SIZE;
            }
            let output = vector
                .checked_add(written)
                .ok_or(super::errno::EFAULT as u64)?;
            super::userptr::write_user_bytes(output, bytes.as_ptr(), count)?;
            written += count as u64;
        }
        Ok(())
    })())
}
