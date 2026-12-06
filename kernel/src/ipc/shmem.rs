//! Shared object mappings and the POSIX shared-memory namespace.
#[path = "shmem/fault.rs"]
mod fault;
pub(crate) use fault::resolve_page;
#[path = "shmem/namespace.rs"]
mod namespace;
#[path = "shmem/object.rs"]
mod object;
#[cfg(target_arch = "aarch64")]
use crate::memory::arch_stub::VirtAddr;
use crate::memory::vma::{MmapFlags, Protection, Vma};
use crate::syscall::errno::{EAGAIN, EINVAL, ENOMEM, EOVERFLOW, ESRCH};
use crate::syscall::memory_common::{self, PAGE_SIZE};
use alloc::sync::Arc;
pub use namespace::{
    access_path, link_fd, link_path, mmap_fd, open_path, rename_path, stat_path, unlink_path,
    virtual_entry,
};
pub(crate) use object::release_frame;
pub(crate) use object::Frame;
pub use object::{page_count, MappingOrigin, ShmMapping, ShmObject};
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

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
        MappingOrigin::SysV,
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
    map_range(obj, 0, len, prot, MmapFlags::SHARED, 0, MappingOrigin::Window, writable)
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
        MappingOrigin::SysV,
        prot.contains(Protection::WRITE),
    )
}

fn map_range(
    obj: &Arc<ShmObject>,
    addr: u64,
    len: u64,
    prot: Protection,
    flags: MmapFlags,
    offset: u64,
    origin: MappingOrigin,
    may_write: bool,
) -> Result<u64, u64> {
    map_range_with_reader(obj, addr, len, prot, flags, offset, origin, may_write, None)
}

/// MAP_TREE's VMA owns the lease; splits share it, unmap/exec/exit drop it.
pub fn map_window_reader(obj: &Arc<ShmObject>, len: u64,
    reader: Arc<crate::window::readers::Reader>) -> Result<u64, u64> {
    map_range_with_reader(obj, 0, len, Protection::READ, MmapFlags::SHARED, 0,
        MappingOrigin::Window, false, Some(reader))
}

fn map_range_with_reader(
    obj: &Arc<ShmObject>, addr: u64, len: u64, prot: Protection, flags: MmapFlags,
    offset: u64, origin: MappingOrigin, may_write: bool,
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
        let fixed = flags.contains(MmapFlags::FIXED) || flags.contains(MmapFlags::FIXED_NOREPLACE);
        #[cfg(target_arch = "x86_64")]
        let low = flags.bits() & 0x40 != 0 && !fixed;
        #[cfg(target_arch = "aarch64")]
        let low = false;
        let floor = if low {
            0x4000_0000
        } else {
            crate::memory::vma::MMAP_REGION_START
        };
        let ceiling = if low {
            0x8000_0000
        } else {
            crate::memory::vma::MMAP_REGION_END
        };
        let in_range = |start: u64| {
            memory_common::is_page_aligned(start)
                && start >= floor
                && start
                    .checked_add(len)
                    .is_some_and(|end| end <= crate::memory::vma::MMAP_REGION_END)
        };
        if process.tables.table.is_none() {
            return Err(ENOMEM as u64);
        }
        let hint = process.mapping.mmap_hint;
        let start = if fixed {
            if !in_range(addr) {
                return Err(EINVAL as u64);
            }
            addr
        } else {
            let requested = memory_common::round_down_to_page(addr);
            if in_range(requested)
                && !process.mapping.vmas
                    .iter()
                    .any(|v| v.start.as_u64() < requested + len && requested < v.end.as_u64())
            {
                requested
            } else {
                if low {
                    let mut end = ceiling;
                    loop {
                        let start = end
                            .checked_sub(len)
                            .filter(|a| *a >= floor)
                            .ok_or(ENOMEM as u64)?;
                        if let Some(vma) = process.mapping.vmas
                            .iter()
                            .find(|v| v.start.as_u64() < end && start < v.end.as_u64())
                        {
                            end = vma.start.as_u64();
                        } else {
                            break start;
                        }
                    }
                } else {
                    memory_common::place_below_hint(process, len).ok_or(ENOMEM as u64)?
                }
            }
        };
        // MAP_LOCKED locks the mapping as mlock would: past RLIMIT_MEMLOCK is
        // EAGAIN (mmap(2)), and room for the lock is reserved, before the
        // range is cleared, so a refusal leaves the mapping a MAP_FIXED
        // request would replace.
        let locked = flags.bits() & 0x2000 != 0;
        if locked {
            let refused = crate::syscall::memory_advice::check_limit(
                process.privileged,
                &process.mapping.limits,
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
            VirtAddr::new(start + len),
            prot,
            flags,
        );
        let mut mapping = ShmMapping::with_origin(obj, origin, may_write);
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

pub fn object_at(addr: u64) -> Option<Arc<ShmObject>> {
    let space = crate::memory::address_space::current()?;
    let mapping = space.read();
    let object = mapping.vmas.iter().find_map(|v| {
        let m = v.shm.as_ref()?;
        m.matches_attachment(v.start.as_u64(), v.shm_offset, addr)
            .then(|| m.object().clone())
    });
    object
}

/// Allocate backing outside the mapping lock, then callers revalidate their
/// VMA under it. ENOMEM is allocation failure; EAGAIN means a concurrent size
/// transition.
pub fn prepare_population(address: u64) -> Result<(), u64> {
    let snapshot = {
        let space = crate::memory::address_space::current().ok_or(ESRCH as u64)?;
        let mapping = space.read();
        let vma = mapping.vmas.iter().find(|v| v.contains(VirtAddr::new(address)));
        population_snapshot(vma, address)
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
/// This walk makes 0 heap allocations. A shrink that fails keeps the old size, so it may
/// not fail once a private copy is gone: that copy's writes would be lost and
/// the next fault would read the shared page again. The one refusal left is a
/// mapped page without a custody record, which is an integrity fault.
fn invalidate_object(object: &ShmObject, len: u64) -> Result<(), u64> {
    use crate::memory::address_space::AddressSpace;
    /// Address spaces taken in one PROCESS_MANAGER hold, kept on the stack.
    const BATCH: usize = 16;
    let first = len.div_ceil(PAGE_SIZE) * PAGE_SIZE;
    // The rows are walked in PID order, a batch at a time. PID allocation
    // has no reuse (`ProcessManager::allocate_ordinary_pid`), so a row that a
    // fork publishes during the walk has a PID above each row walked so far and is
    // reached in a later batch. `walked` is the PID of the last row whose
    // space was walked to its end.
    let mut walked = 0u64;
    loop {
        // Taken under PROCESS_MANAGER and walked after it is released, each
        // space under its own locks (E2.8).
        let mut batch: [Option<(u64, Arc<AddressSpace>)>; BATCH] = Default::default();
        {
            let guard = crate::process::manager();
            if crate::memory::fork_copy::any_forming() {
                drop(guard);
                crate::task::scheduler::yield_current();
                continue;
            }
            let Some(manager) = guard.as_ref() else {
                return Ok(());
            };
            let mut taken = 0;
            for (pid, process) in manager.iter_processes() {
                if taken == BATCH {
                    break;
                }
                let pid = pid.as_u64();
                let Some(space) = process.address_space.as_ref() else {
                    continue;
                };
                if pid <= walked || batch[..taken].iter().flatten().any(|(_, seen)| Arc::ptr_eq(seen, space)) {
                    continue;
                }
                batch[taken] = Some((pid, space.clone()));
                taken += 1;
            }
            if taken == 0 {
                return Ok(());
            }
        }
        let mut removed = 0;
        'spaces: for (pid, space) in batch.iter().flatten() {
            let mapping = space.read();
            let mut tables = space.tables();
            let Some(table) = tables.table.as_deref_mut() else {
                walked = *pid;
                continue;
            };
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
                        // This space is taken again from its start.
                        break 'spaces;
                    }
                }
            }
            walked = *pid;
        }
        drop(batch);
        // First-touch publication is blocked by object.resizing, so a walked
        // space gains no page past `first`, and a fork of one copies 0 such pages.
        if removed == 64 {
            crate::task::scheduler::yield_current();
        }
    }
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
    if !process.mapping.vmas
        .iter()
        .any(|v| v.shm.is_some() && v.contains(VirtAddr::new(address)))
    {
        return None;
    }
    Some((|| {
        use crate::memory::file_map::{Access, FaultOutcome};
        let table = process.tables.table.as_deref_mut().ok_or(ENOMEM as u64)?;
        let vma = process.mapping.vmas
            .iter()
            .find(|v| v.contains(VirtAddr::new(address)))
            .ok_or(ENOMEM as u64)?;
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
            FaultOutcome::Resolved | FaultOutcome::NotFile => {
                Ok(table.translate(VirtAddr::new(address)).is_some())
            }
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
    #[cfg(target_arch = "aarch64")]
    use crate::memory::arch_stub::{Page, Size4KiB};
    #[cfg(target_arch = "x86_64")]
    use x86_64::structures::paging::{Page, Size4KiB};
    let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
    let Some((frame, _)) = table.get_page_info(page) else {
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
