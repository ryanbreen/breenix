//! Shared object mappings and the POSIX shared-memory namespace.
#[path = "shmem/fault.rs"]
mod fault;
pub(crate) use fault::resolve_page;
#[path = "shmem/namespace.rs"]
mod namespace;
#[path = "shmem/object.rs"]
mod object;
#[cfg(target_arch = "aarch64")]
use crate::memory::arch_stub::{Page, Size4KiB, VirtAddr};
use crate::memory::vma::{MmapFlags, Protection, Vma};
use crate::syscall::errno::{EAGAIN, EEXIST, EINVAL, ENOMEM, EOVERFLOW, ESRCH};
use crate::syscall::memory_common::{self, PAGE_SIZE};
use alloc::sync::Arc;
pub use namespace::{
    access_path, is_shm_path, link_fd, link_path, open_path, rename_path, stat_path, unlink_path,
    virtual_entry,
};
pub(crate) use namespace::{facts, mmap_source, mmap_shm, named, whole, RunningMemfd, ShmFile, PIECE};
pub(crate) use object::{release_frame, seal, Running};
pub(crate) use object::Frame;
pub use object::{page_count, Attachment, MappingOrigin, ShmMapping, ShmObject};
#[cfg(target_arch = "x86_64")]
use x86_64::{structures::paging::{Page, Size4KiB}, VirtAddr};

pub fn map_object(
    obj: &Arc<ShmObject>,
    addr: u64,
    len: u64,
    prot: Protection,
    fixed: bool,
) -> Result<u64, u64> {
    let flags = MmapFlags::from_bits_truncate(
        MmapFlags::SHARED.bits() | if fixed { MmapFlags::FIXED.bits() } else { 0 },
    );
    map_range(
        obj,
        addr,
        len,
        prot,
        flags,
        0,
        MappingOrigin::attached,
        prot.contains(Protection::WRITE),
    )
}

/// Map a window object (`crate::window`) into the current process: shared, read-write or
/// read-only, never copied by fork, and counted against `RLIMIT_AS` like any mapping.
pub fn map_window(obj: &Arc<ShmObject>, len: u64, writable: bool) -> Result<u64, u64> {
    let prot = if writable {
        Protection::from_bits_truncate(Protection::READ.bits() | Protection::WRITE.bits())
    } else {
        Protection::READ
    };
    map_range(obj, 0, len, prot, MmapFlags::SHARED, 0, |_| MappingOrigin::Window, writable)
}

/// Map the first `len` bytes of `obj` into the current process, read-write and shared, as
/// mmap(2) maps a file in memory.
pub fn map_shared(obj: &Arc<ShmObject>, len: u64) -> Result<u64, u64> {
    let prot = Protection::from_bits_truncate(Protection::READ.bits() | Protection::WRITE.bits());
    map_range(obj, 0, len, prot, MmapFlags::SHARED, 0, |_| MappingOrigin::Mmap, true)
}

/// Atomically refuse an occupied fixed address, for shmat without SHM_REMAP.
/// The original map_object signature remains available to existing callers.
pub fn map_object_noreplace(
    obj: &Arc<ShmObject>,
    addr: u64,
    len: u64,
    prot: Protection,
) -> Result<u64, u64> {
    let flags =
        MmapFlags::from_bits_truncate(MmapFlags::SHARED.bits() | MmapFlags::FIXED_NOREPLACE.bits());
    map_range(
        obj,
        addr,
        len,
        prot,
        flags,
        0,
        MappingOrigin::attached,
        prot.contains(Protection::WRITE),
    )
}

/// Map `obj` from byte `offset`; `origin` gives the mapping's from its address.
fn map_range(
    obj: &Arc<ShmObject>,
    addr: u64,
    len: u64,
    prot: Protection,
    flags: MmapFlags,
    offset: u64,
    origin: fn(u64) -> MappingOrigin,
    may_write: bool,
) -> Result<u64, u64> {
    map_range_with_reader(obj, addr, len, prot, flags, offset, origin, may_write, None)
}

/// MAP_TREE's VMA owns the lease; splits share it, unmap/exec/exit drop it.
pub fn map_window_reader(obj: &Arc<ShmObject>, len: u64,
    reader: Arc<crate::window::readers::Reader>) -> Result<u64, u64> {
    map_range_with_reader(obj, 0, len, Protection::READ, MmapFlags::SHARED, 0,
        |_| MappingOrigin::Window, false, Some(reader))
}

/// Where a mapping of `len` bytes, a whole number of pages, starts, as mmap(2)
/// has it: at `addr` with MAP_FIXED, or with MAP_FIXED_NOREPLACE when nothing
/// is mapped there (else EEXIST); otherwise at the hint `addr` if it is free,
/// or below the mapping hint, neither of which MAP_32BIT allows (ENOMEM). The
/// mapping lock held exclusive.
fn place(
    process: &mut crate::memory::address_space::SpaceMut<'_>, addr: u64, len: u64, flags: MmapFlags,
) -> Result<u64, u64> {
    use crate::memory::vma::{MMAP_REGION_END, MMAP_REGION_START};
    let noreplace = flags.contains(MmapFlags::FIXED_NOREPLACE);
    if flags.wants_first_2_gb() {
        return Err(ENOMEM as u64);
    }
    if !noreplace && !flags.contains(MmapFlags::FIXED) {
        return crate::syscall::mmap::free_hint(process, addr, len)
            .or_else(|| memory_common::place_below_hint(process, len))
            .ok_or(ENOMEM as u64);
    }
    let end = addr
        .checked_add(len)
        .filter(|&end| memory_common::is_page_aligned(addr) && addr >= MMAP_REGION_START && end <= MMAP_REGION_END)
        .ok_or(EINVAL as u64)?;
    if noreplace && process.mapping.overlapping_vma(addr, end).is_some() {
        return Err(EEXIST as u64);
    }
    Ok(addr)
}

fn map_range_with_reader(
    obj: &Arc<ShmObject>, addr: u64, len: u64, prot: Protection, flags: MmapFlags,
    offset: u64, origin: fn(u64) -> MappingOrigin, may_write: bool,
    reader: Option<Arc<crate::window::readers::Reader>>,
) -> Result<u64, u64> {
    if len == 0 || !memory_common::is_page_aligned(offset) {
        return Err(EINVAL as u64);
    }
    let len = len.checked_add(PAGE_SIZE - 1).ok_or(ENOMEM as u64)? & !(PAGE_SIZE - 1);
    offset
        .checked_add(len)
        .filter(|end| *end <= i64::MAX as u64)
        .ok_or(EOVERFLOW as u64)?;
    // Select and publish the sparse VMA in the SAME mapping-lock section. No
    // page allocation separates placement from reservation; a racing mmap
    // cannot claim the chosen range. clear_for_mapping owns fixed-map/limit
    // checks.
    let address_space = crate::memory::address_space::current().ok_or(ESRCH as u64)?;
    let (start, populate) = {
        let process = &mut address_space.change_current();
        let hint = process.mapping.mmap_hint;
        let start = place(process, addr, len, flags)?;
        // MAP_LOCKED locks the mapping as mlock would: past RLIMIT_MEMLOCK is
        // EAGAIN (mmap(2)), and room for the lock is reserved, before the
        // range is cleared, so a refusal leaves the mapping a MAP_FIXED
        // request would replace.
        let locked = flags.bits() & 0x2000 != 0;
        if locked {
            let refused = crate::syscall::memory_advice::check_limit(
                process.privileged,
                process.mapping.caller_limits(),
                &process.tables.memory_locks,
                process.tables.memory_locks.additional(start, start + len),
            )
            .map_err(|_| EAGAIN as u64)
            .and_then(|()| process.tables.memory_locks.reserve_split());
            if let Err(e) = refused {
                memory_common::release_placement(process, start, start + len);
                process.mapping.mmap_hint = hint;
                return Err(e);
            }
        }
        if let Err(e) = crate::syscall::mmap::clear_for_mapping(
            process,
            start,
            start + len,
            prot,
            flags,
            crate::syscall::mmap::EmptyTables::Reclaim,
        ) {
            process.mapping.mmap_hint = hint;
            return Err(e);
        }
        let mut vma = Vma::new(
            VirtAddr::new(start),
            crate::memory::vma::RangeEnd::new(start + len),
            prot,
            flags,
        );
        let mut mapping = ShmMapping::with_origin(obj, origin(start), may_write, flags.contains(MmapFlags::SHARED));
        mapping.tree_reader = reader;
        vma.shm = Some(mapping);
        vma.shm_offset = offset;
        process.push_vma(vma);
        crate::syscall::memory_advice::record_future(&mut process.tables, start, start + len);
        if locked {
            // The room reserved above holds: the clear's removal reserved its
            // own split, and an MCL_FUTURE record of this range merges.
            process.tables.memory_locks
                .insert_reserved(start, start + len)
                .expect("reserved MAP_LOCKED interval");
        }
        (
            start,
            locked || (process.tables.memory_locks.future && !process.tables.memory_locks.onfault),
        )
    };
    if populate || (flags.contains(MmapFlags::POPULATE) && flags.bits() & 0x10000 == 0) {
        // MAP_POPULATE and MAP_LOCKED populate as far as they can: neither
        // fails the mapping when population runs out of memory (mmap(2)).
        // A lock is kept even if part of the mapping hits EOF/OOM.
        let _ = crate::syscall::memory_advice::populate(start, start + len);
    }
    Ok(start)
}

/// Allocate backing outside the mapping lock, then callers revalidate their
/// VMA under it. ENOMEM is allocation failure; EAGAIN means a concurrent size
/// transition.
pub fn prepare_population(address: u64) -> Result<(), u64> {
    let snapshot = {
        let space = crate::memory::address_space::current().ok_or(ESRCH as u64)?;
        let mapping = space.read();
        population_snapshot(mapping.vma_at(address), address)
    };
    if let Some((object, offset, _)) = snapshot {
        match object.ensure_page(offset) {
            Err(e) if e == EAGAIN as u64 => {}
            result => result?,
        }
    }
    Ok(())
}
pub(crate) fn population_snapshot(
    vma: Option<&Vma>,
    address: u64,
) -> Option<(Arc<ShmObject>, u64, Protection)> {
    let v = vma?;
    let m = v.shm.as_ref()?;
    Some((
        m.object().clone(),
        v.shm_offset + memory_common::round_down_to_page(address) - v.start.as_u64(),
        v.prot,
    ))
}

/// Invalidate an object's resident pages beyond the new rounded EOF,
/// including MAP_PRIVATE copies. VMAs retain their offsets and size so later
/// touches get SIGBUS and regrowth faults onto the new canonical object page.
///
/// The spaces are walked in the order of their numbers, as many as there were when the
/// walk began (`SpaceWalk`). A fork's child has its space's number after its parent's, so a
/// child that copied pages before its parent was walked is still ahead of the walk, either
/// as a row or as a fork's (`Next::Child`), and a child that copied later copied none.
///
/// A space numbered since the walk began has none of these pages either, so it is not
/// walked. `object.resizing` was set before, under the object's lock:
/// - a fault in it is refused the object's pages until the resize ends, and those past the
///   new end after that;
/// - a fork that made it reads the object's lock after it took the number, so it finds the
///   shrink and leaves these pages out (`not_for_a_fork`). One that found
///   none had its number before the shrink began, and is walked, or copies after the walk;
/// - exec(2) maps no object that was there before.
///
/// This walk makes 0 heap allocations. A shrink that fails keeps the old size, so it may
/// not fail once a private copy is gone: that copy's writes would be lost and
/// the next fault would read the shared page again. The one refusal left is a
/// mapped page without a custody record, which is an integrity fault.
fn invalidate_object(object: &ShmObject, len: u64) -> Result<(), u64> {
    use crate::memory::space_walk::{Next, SpaceWalk};
    let first = len.div_ceil(PAGE_SIZE) * PAGE_SIZE;
    // First-touch publication is blocked by object.resizing, so a walked space
    // gains no page past `first`, and a fork of one copies 0 such pages.
    let mut walk = SpaceWalk::new();
    loop {
        // One space at a time is taken under PROCESS_MANAGER, and walked after
        // it is released, under its own locks (E2.8). With more, a fork of the
        // last could give its child a number among them.
        let next = {
            let guard = crate::process::manager();
            let Some(manager) = guard.as_ref() else {
                return Ok(());
            };
            walk.next(manager)
        };
        match next {
            Next::Space(space) => {
                while !remove_pages(&space, object, first)? {
                    // Work of its own, in parts: others may run between them.
                    crate::task::scheduler::yield_current();
                }
                walk.walked(&space);
            }
            Next::Child(child) => crate::memory::fork_copy::wait_for_child(child),
            Next::End => return Ok(()),
        }
    }
}

/// The part of a mapping whose pages a fork does not give the child: all of a window's,
/// which the kernel marks do-not-copy, and of an object that shrinks now what is past its
/// new end. The shrink does not look into a space that was made after it began
/// (`invalidate_object`), and the parent may still have these pages. The child's space has
/// its number already.
pub(crate) fn not_for_a_fork(vma: &Vma) -> Option<(u64, u64)> {
    let shm = vma.shm.as_ref()?;
    let (start, end) = (vma.start.as_u64(), vma.end.as_u64());
    let from = if shm.origin() == MappingOrigin::Window {
        start
    } else {
        start.saturating_add(shm.object().cut()?.saturating_sub(vma.shm_offset))
    };
    (from < end).then_some((from, end))
}

/// Take the pages of `object` from offset `first` on out of `space`, at most 64:
/// whether that was all of them.
fn remove_pages(
    space: &crate::memory::address_space::AddressSpace, object: &ShmObject, first: u64,
) -> Result<bool, u64> {
    let mapping = space.read();
    let mut tables = space.tables();
    let Some(table) = tables.table.as_deref_mut() else {
        return Ok(true);
    };
    let mut removed = 0;
    for vma in mapping.vmas.iter() {
        if !vma
            .shm
            .as_ref()
            .is_some_and(|m| core::ptr::eq(m.object().as_ref(), object))
        {
            continue;
        }
        let mut cursor = vma
            .start
            .as_u64()
            .saturating_add(first.saturating_sub(vma.shm_offset));
        while let Some(page) = table.next_mapped_page(cursor, vma.end.as_u64()) {
            cursor = page.start_address().as_u64() + PAGE_SIZE;
            table
                .unmap_page_deferred(page)
                .map_err(|_| ENOMEM as u64)?
                .flush()
                .release();
            removed += 1;
            if removed == 64 {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Maximum mapping rights are captured at mmap/shmat, independent of later chmod. A
/// window mapping's protection belongs to the window interface (a committed buffer stays
/// read-only until it is acquired again), so mprotect refuses it.
pub fn mprotect_allowed(vma: &Vma, prot: Protection) -> bool {
    if vma.shm.as_ref().is_some_and(|m| m.origin() == MappingOrigin::Window) {
        return false;
    }
    !prot.contains(Protection::WRITE) || vma.shm.as_ref().is_none_or(|m| m.may_write())
}
/// Population runs under the mapping lock, after prepare_population
/// allocated outside it.
pub fn populate_page(
    process: &mut crate::memory::address_space::SpaceMut<'_>,
    address: u64,
) -> Option<Result<bool, u64>> {
    let vma = process.mapping.vma_at(address).filter(|vma| vma.shm.is_some())?;
    Some((|| {
        use crate::memory::file_map::{Access, FaultOutcome};
        let table = process.tables.table.as_deref_mut().ok_or(ENOMEM as u64)?;
        if vma.prot == Protection::NONE {
            return Err(ENOMEM as u64);
        }
        let access = if vma.prot.contains(Protection::WRITE) {
            Access::Write
        } else if vma.prot.contains(Protection::READ) {
            Access::Read
        } else {
            Access::Execute
        };
        match resolve_page(table, core::slice::from_ref(vma), address, access) {
            // Under the mapping lock no fork copies the table: no copy wait
            // (`leaf_under_mapping_lock`).
            FaultOutcome::Resolved | FaultOutcome::NotFile => Ok(table
                .leaf_under_mapping_lock(Page::<Size4KiB>::containing_address(VirtAddr::new(address)))
                .is_some()),
            FaultOutcome::Again | FaultOutcome::Moving => Ok(false),
            _ => Err(ENOMEM as u64),
        }
    })())
}

/// Preserve lazy private CoW on a WRITE upgrade; removing WRITE also removes
/// the CoW marker, which generic fault handlers interpret as permission to write.
/// true tells mprotect that this page's flags are handled here.
pub fn protect_page(
    table: &mut crate::memory::process_memory::ProcessPageTable,
    vma: &Vma,
    address: u64,
    prot: Protection,
) -> Result<bool, u64> {
    if vma.shm.is_none() || !vma.flags.contains(MmapFlags::PRIVATE) {
        return Ok(false);
    }
    let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
    // mprotect holds the mapping lock exclusive, so no fork copies the
    // table: no copy wait (`leaf_under_mapping_lock`).
    let Some((frame, _)) = table.leaf_under_mapping_lock(page) else {
        return Ok(true);
    };
    let mut flags = crate::memory::anon_map::page_flags(prot);
    if prot.contains(Protection::WRITE) && crate::memory::frame_metadata::frame_is_shared(frame) {
        flags = crate::memory::process_memory::make_cow_flags(flags);
    }
    table
        .update_page_flags(page, flags)
        .map_err(|_| ENOMEM as u64)?;
    Ok(true)
}
