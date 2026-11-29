//! Memory mapping system calls (mmap, munmap)
//!
//! This module implements mmap() and munmap() for mapping and unmapping
//! memory regions in userspace process address spaces.
//!
//! This module is architecture-independent - it uses conditional imports to support
//! both x86_64 and ARM64.

use crate::fs::{errno::Errno, vfs::VNode};
use alloc::sync::Arc;
use crate::memory::vma::{MmapFlags, Protection, Vma};
use crate::syscall::{ErrorCode, SyscallResult};

// Conditional imports based on architecture
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::VirtAddr;

// Import common memory syscall helpers
use crate::syscall::memory_common::{
    allocate_zeroed_frames, get_current_thread_id, is_page_aligned, map_prepared_frames,
    place_below_hint, PAGE_SIZE,
};

extern crate alloc;

/// Whether `fd` is an open descriptor of the calling process.
fn descriptor_is_open(fd: i32) -> bool {
    let Some(thread_id) = get_current_thread_id() else {
        return false;
    };
    let manager_guard = crate::process::manager();
    manager_guard
        .as_ref()
        .and_then(|manager| manager.find_process_by_thread(thread_id))
        .map_or(false, |(_pid, process)| process.fd_table.get(fd).is_some())
}

/// Syscall 9: mmap - Map memory into process address space
///
/// Arguments:
/// - addr: Hint address (0 = kernel chooses, or specific addr with MAP_FIXED)
/// - length: Size of mapping (will be rounded up to page size)
/// - prot: Protection flags (PROT_READ=1, PROT_WRITE=2, PROT_EXEC=4)
/// - flags: MAP_SHARED=1, MAP_PRIVATE=2, MAP_FIXED=0x10, MAP_ANONYMOUS=0x20
/// - fd: File descriptor (-1 for anonymous)
/// - offset: File offset (0 for anonymous)
///
/// Returns: Start address of mapping on success, or negative errno
pub fn sys_mmap(
    addr: u64,
    length: u64,
    prot: u32,
    flags: u32,
    fd: i64,
    offset: u64,
) -> SyscallResult {
    let prot = Protection::from_bits_truncate(prot);
    let flags = MmapFlags::from_bits_truncate(flags);
    let noreplace = flags.contains(MmapFlags::FIXED_NOREPLACE);
    let fixed = noreplace || flags.contains(MmapFlags::FIXED);

    log::trace!(
        "sys_mmap: addr={:#x} length={:#x} prot={:?} flags={:?} fd={} offset={:#x}",
        addr,
        length,
        prot,
        flags,
        fd,
        offset
    );

    // A file mapping names a descriptor, which is looked up before any other
    // argument is checked: one that is not open is EBADF. Argument errors
    // (EINVAL) come next, and then the descriptor's kind and access mode.
    if !flags.contains(MmapFlags::ANONYMOUS) && !descriptor_is_open(fd as i32) {
        return SyscallResult::Err(crate::syscall::errno::EBADF as u64);
    }

    // Validate length
    if length == 0 {
        log::warn!("sys_mmap: length is 0");
        return SyscallResult::Err(ErrorCode::InvalidArgument as u64);
    }

    let file = if flags.contains(MmapFlags::ANONYMOUS) {
        None
    } else {
        if let Some(r) = crate::ipc::shmem::mmap_fd(fd as i32, addr, length, prot, flags, offset) {
            return r;
        }
        match file_mapping(fd as i32, length, prot, flags, offset) {
            Ok(handle) => Some(handle),
            Err(errno) => return SyscallResult::Err(errno),
        }
    };

    // Round length up to page size
    let Some(rounded) = length.checked_add(PAGE_SIZE - 1) else {
        return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
    };
    let length = rounded & !(PAGE_SIZE - 1);

    // Must specify exactly one of MAP_SHARED or MAP_PRIVATE
    let is_shared = flags.contains(MmapFlags::SHARED);
    let is_private = flags.contains(MmapFlags::PRIVATE);
    if (!is_shared && !is_private) || (file.is_none() && is_shared && is_private) {
        log::warn!("sys_mmap: must specify MAP_SHARED or MAP_PRIVATE");
        return SyscallResult::Err(ErrorCode::InvalidArgument as u64);
    }

    // File descriptor should be -1 for anonymous mappings
    if file.is_none() && fd != -1 {
        log::warn!("sys_mmap: fd must be -1 for MAP_ANONYMOUS");
        return SyscallResult::Err(ErrorCode::InvalidArgument as u64);
    }

    // Get current thread and process
    let current_thread_id = match get_current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_mmap: No current thread in per-CPU data!");
            return SyscallResult::Err(ErrorCode::NoSuchProcess as u64);
        }
    };

    // Choose the region under PROCESS_MANAGER, then release it: the frames are
    // allocated and zeroed with no lock held, and map_prepared_frames maps them
    // under the lock a chunk at a time, re-checking the region and the page
    // table in each section. Holding the lock (IRQs off on ARM64) across
    // hundreds of allocations starved every other CPU spinning in manager().
    // The hint before this call chose an address below it; a mapping that
    // then fails gives the address back.
    let mut previous_hint = None;
    let (start_addr, end_addr, root) = {
        let mut manager_guard = crate::process::manager_for_address_space(current_thread_id);
        let manager = match *manager_guard {
            Some(ref mut m) => m,
            None => {
                return SyscallResult::Err(ErrorCode::NoSuchProcess as u64);
            }
        };

        let (_pid, process) = match manager.find_address_space_by_thread_mut(current_thread_id) {
            Some(p) => p,
            None => {
                log::error!(
                    "sys_mmap: No process found for thread_id={}",
                    current_thread_id
                );
                return SyscallResult::Err(ErrorCode::NoSuchProcess as u64);
            }
        };

        // A fixed mapping (MAP_FIXED, or MAP_FIXED_NOREPLACE, which refuses to
        // replace anything) is placed at `addr` exactly. It bypasses the
        // placement below, so it needs its own region check: the mapping must
        // land wholly inside the mmap region the validator polices, or the
        // address mmap returns is memory userspace can touch directly but no
        // syscall can ever accept via a user pointer (#742 M-2).
        //
        // This is a Linux-semantics deviation, deliberately (PR #744 review
        // F7): real MAP_FIXED is allowed to land anywhere in the process's
        // address space, including inside its own code/data or stack
        // windows. A mapping placed there could clobber the ELF image or a
        // live stack, so this check refuses MAP_FIXED outside the mmap region.
        let (covered, covered_data) = if fixed {
            if !is_page_aligned(addr) {
                log::warn!("sys_mmap: MAP_FIXED requires page-aligned address");
                return SyscallResult::Err(ErrorCode::InvalidArgument as u64);
            }
            let Some(end) = addr.checked_add(length) else {
                log::warn!("sys_mmap: addr + length would overflow");
                return SyscallResult::Err(ErrorCode::InvalidArgument as u64);
            };
            if addr < crate::memory::vma::MMAP_REGION_START
                || end > crate::memory::vma::MMAP_REGION_END
            {
                log::warn!(
                    "sys_mmap: MAP_FIXED region {:#x}..{:#x} escapes the mmap region [{:#x}, {:#x})",
                    addr,
                    end,
                    crate::memory::vma::MMAP_REGION_START,
                    crate::memory::vma::MMAP_REGION_END
                );
                return SyscallResult::Err(ErrorCode::InvalidArgument as u64);
            }
            if noreplace && range_is_mapped(process, addr, end) {
                return SyscallResult::Err(crate::syscall::errno::EEXIST as u64);
            }
            // What the mapping replaces is not charged again.
            covered_bytes(process, addr, end)
        } else {
            (0, 0)
        };

        // Checked again against the live mappings where the VMA is installed.
        if !within_limits(process, length, (covered, covered_data), prot, flags) {
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        }

        // Under mlockall(MCL_FUTURE) the mapping is locked, beside what is
        // locked already.
        let lock_bytes = if fixed {
            process.memory_locks.additional(addr, addr + length)
        } else {
            length
        };
        if let Err(errno) = super::memory_advice::prepare_future_mapping(process, lock_bytes) {
            return SyscallResult::Err(errno);
        }

        // Otherwise a free, page-aligned hint is used as it is, and failing
        // that the mapping goes in the highest free range below the process's
        // mmap hint, whose floor is `MMAP_REGION_START` itself -- the same
        // constant `is_valid_user_range`'s mmap arm polices (#742).
        let start_addr = if fixed {
            addr
        } else if let Some(start) = free_hint(process, addr, length) {
            start
        } else {
            previous_hint = Some(process.mmap_hint);
            match place_below_hint(process, length) {
                Some(start) => start,
                None => {
                    log::error!("sys_mmap: out of mmap space");
                    return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
                }
            }
        };
        let end_addr = start_addr + length;

        log::trace!(
            "sys_mmap: allocating region {:#x}..{:#x}",
            start_addr,
            end_addr
        );

        if process.page_table.is_none() {
            log::error!("sys_mmap: No page table for process!");
            super::memory_common::release_placement(process, start_addr, end_addr);
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        }
        // Room for the VMA and the pieces a replacement leaves, made before a
        // file mapping clears set-ID bits; clear_for_mapping reserves again,
        // which allocates only if another mapping used this room meanwhile.
        if process.vmas.try_reserve(3).is_err() {
            super::memory_common::release_placement(process, start_addr, end_addr);
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        }
        let Some(page_table) = process.page_table.as_mut() else {
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        };

        let root = page_table.level_4_frame().start_address().as_u64();
        (start_addr, end_addr, root)
    };

    let give_back = |errno: u64| {
        if let Some(hint) = previous_hint {
            restore_mmap_hint(current_thread_id, start_addr, hint);
        }
        SyscallResult::Err(errno)
    };

    if let Some((description, handle, may_write)) = file {
        return match map_file(
            description,
            handle,
            current_thread_id,
            root,
            Vma::new(
                VirtAddr::new(start_addr),
                VirtAddr::new(end_addr),
                prot,
                flags,
            ),
            offset / PAGE_SIZE,
            may_write,
        ) {
            Ok((start, eager)) => {
                if eager {
                    let _ = super::memory_advice::populate(current_thread_id, start, end_addr);
                }
                SyscallResult::Ok(start)
            }
            Err(errno) => give_back(errno),
        };
    }

    if is_private && !flags.contains(MmapFlags::POPULATE) {
        let mut guard = crate::process::manager_for_address_space(current_thread_id);
        let Some((_, process)) = guard
            .as_mut()
            .and_then(|m| m.find_address_space_by_thread_mut(current_thread_id))
        else {
            drop(guard);
            return give_back(ErrorCode::NoSuchProcess as u64);
        };
        let vma = Vma::new(
            VirtAddr::new(start_addr),
            VirtAddr::new(end_addr),
            prot,
            flags,
        );
        if let Err(errno) =
            clear_for_mapping(process, start_addr, end_addr, prot, flags, EmptyTables::Reclaim)
        {
            drop(guard);
            return give_back(errno);
        }
        process.push_vma(vma);
        super::memory_advice::record_future(process, start_addr, end_addr);
        let eager = process.memory_locks.future && !process.memory_locks.onfault;
        drop(guard);
        if eager {
            let _ = super::memory_advice::populate(current_thread_id, start_addr, end_addr);
        }
        return SyscallResult::Ok(start_addr);
    }

    let page_count = ((end_addr - start_addr) / PAGE_SIZE) as usize;
    let Some(frames) = allocate_zeroed_frames(page_count) else {
        log::error!("sys_mmap: OOM allocating {} frames", page_count);
        return give_back(ErrorCode::OutOfMemory as u64);
    };
    let vma = Vma::new(
        VirtAddr::new(start_addr),
        VirtAddr::new(end_addr),
        prot,
        flags,
    );
    // Pages another thread unmapped while they were installed stay unmapped,
    // as if it had unmapped them after this call returned.
    let populate = match map_prepared_frames(
        current_thread_id,
        root,
        start_addr,
        frames,
        crate::memory::anon_map::page_flags(prot),
        vma,
    ) {
        Ok(mapping) => mapping.populate,
        Err(errno) => return give_back(errno),
    };
    if populate {
        let _ = super::memory_advice::populate(current_thread_id, start_addr, end_addr);
    }

    SyscallResult::Ok(start_addr)
}

/// A failed mmap that took the address below `hint` gives it back, unless a
/// later mmap has already moved the hint on, and gives back its placement.
fn restore_mmap_hint(thread_id: u64, start: u64, hint: u64) {
    let mut manager_guard = crate::process::manager_for_address_space(thread_id);
    if let Some((_, process)) = manager_guard
        .as_mut()
        .and_then(|manager| manager.find_address_space_by_thread_mut(thread_id))
    {
        super::memory_common::release_placement(process, start, start + PAGE_SIZE);
        if process.mmap_hint == start {
            process.mmap_hint = hint;
        }
    }
}

/// Whether any VMA of `process` overlaps `[start, end)`.
fn range_is_mapped(process: &crate::process::Process, start: u64, end: u64) -> bool {
    process
        .vmas
        .iter()
        .any(|vma| vma.start.as_u64() < end && start < vma.end.as_u64())
}

/// The bytes of `[start, end)` that VMAs of `process` already cover, and how
/// many of those are private and writable (charged to RLIMIT_DATA).
fn covered_bytes(process: &crate::process::Process, start: u64, end: u64) -> (u64, u64) {
    let mut covered = (0, 0);
    for vma in &process.vmas {
        let bytes = end
            .min(vma.end.as_u64())
            .saturating_sub(start.max(vma.start.as_u64()));
        covered.0 += bytes;
        if vma.flags.contains(MmapFlags::PRIVATE) && vma.prot.contains(Protection::WRITE) {
            covered.1 += bytes;
        }
    }
    covered
}

/// Whether a mapping of `length` bytes with `prot` and `flags` fits
/// `process`'s RLIMIT_AS and RLIMIT_DATA, given the bytes of the live mappings
/// it replaces and how many of those are private and writable (`covered`),
/// which are not charged again.
fn within_limits(
    process: &crate::process::Process,
    length: u64,
    covered: (u64, u64),
    prot: Protection,
    flags: MmapFlags,
) -> bool {
    process
        .mapped_bytes()
        .saturating_sub(covered.0)
        .saturating_add(length)
        <= process.limits.get(crate::process::limits::AS).soft
        && !(flags.contains(MmapFlags::PRIVATE)
            && prot.contains(Protection::WRITE)
            && process
                .data_bytes()
                .saturating_sub(covered.1)
                .saturating_add(length)
                > process.limits.get(crate::process::limits::DATA).soft)
}

/// The hint `addr`, rounded down to a page as Linux rounds it, if `length`
/// bytes there lie inside the mmap region with nothing mapped: a mapping made
/// without MAP_FIXED is placed exactly there, as Linux places it.
fn free_hint(process: &crate::process::Process, addr: u64, length: u64) -> Option<u64> {
    let start = addr & !(PAGE_SIZE - 1);
    if start == 0 {
        return None;
    }
    let end = start.checked_add(length)?;
    (start >= crate::memory::vma::MMAP_REGION_START
        && end <= crate::memory::vma::MMAP_REGION_END
        && !range_is_mapped(process, start, end)
        && !super::memory_common::placement_pending(process, start, end))
    .then_some(start)
}

/// What `unmap_range` does with the page tables the removed range leaves
/// empty.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmptyTables {
    /// Give back those no surviving VMA needs, as munmap does.
    Reclaim,
    /// Keep them: a new mapping of the range, prepared before the range was
    /// cleared, maps into them.
    Keep,
}

/// Make `[start, end)` ready for a new VMA with `prot` and `flags`, with room
/// reserved to push it and, under mlockall(MCL_FUTURE), to record its lock
/// (EAGAIN past RLIMIT_MEMLOCK). The mapping must fit RLIMIT_AS and
/// RLIMIT_DATA against the live mappings (ENOMEM), which may have changed
/// since the caller first checked. MAP_FIXED unmaps what is there, splitting
/// VMAs that extend past either end, in the same PROCESS_MANAGER section as
/// the caller's push, so no other thread sees the range empty. Any other
/// mapping finds the range taken because another thread mapped there after it
/// was chosen: EEXIST for MAP_FIXED_NOREPLACE, ENOMEM otherwise. The
/// refusals come before the replaced mapping is removed, so a refused
/// MAP_FIXED leaves it, and its data, as they were. `tables` says what the
/// removal does with the tables it empties.
pub(crate) fn clear_for_mapping(
    process: &mut crate::process::Process,
    start: u64,
    end: u64,
    prot: Protection,
    flags: MmapFlags,
    tables: EmptyTables,
) -> Result<(), u64> {
    // The range is published now, or refused: either way it is no longer a
    // placement waiting to be published.
    super::memory_common::release_placement(process, start, end);
    // A replacement removes VMAs and pushes up to two pieces of them.
    if process.vmas.try_reserve(3).is_err() {
        return Err(ErrorCode::OutOfMemory as u64);
    }
    let mapped = range_is_mapped(process, start, end);
    if mapped && flags.contains(MmapFlags::FIXED_NOREPLACE) {
        return Err(crate::syscall::errno::EEXIST as u64);
    }
    if mapped && !flags.contains(MmapFlags::FIXED) {
        return Err(ErrorCode::OutOfMemory as u64);
    }
    if !within_limits(
        process,
        end - start,
        covered_bytes(process, start, end),
        prot,
        flags,
    ) {
        return Err(ErrorCode::OutOfMemory as u64);
    }
    // Under mlockall(MCL_FUTURE), room to record the new VMA's lock, which
    // the caller records once it has pushed the VMA.
    super::memory_advice::prepare_future_mapping(
        process,
        process.memory_locks.additional(start, end),
    )?;
    if !mapped {
        return Ok(());
    }
    unmap_range(process, start, end, tables)
}

/// The descriptor, file handle and write access for a file-backed mmap
/// request, or its errno. The descriptor is known to be open and `length`
/// nonzero.
fn file_mapping(
    fd: i32,
    length: u64,
    prot: Protection,
    flags: MmapFlags,
    offset: u64,
) -> Result<(crate::ipc::fd::FileDescriptor, Arc<VNode>, bool), u64> {
    use crate::syscall::errno::{EACCES, EINVAL, ENODEV, ENOMEM, EOVERFLOW};
    let kind = flags.bits() & 3;
    if kind == 0 || !is_page_aligned(offset) {
        return Err(EINVAL as u64);
    }
    // These Linux hints need no additional machinery: mmap populates the
    // resident cache eagerly, physical pages are unswappable, and virtual
    // address reservations do not commit anonymous backing here.
    const SHARED_FLAGS: u32 = 3 | 0x10 | 0x2000 | 0x4000 | 0x8000;
    if kind == 3 && flags.bits() & !SHARED_FLAGS != 0 {
        return Err(crate::syscall::errno::EOPNOTSUPP as u64);
    }
    let pages = length.div_ceil(PAGE_SIZE);
    if (offset / PAGE_SIZE).checked_add(pages).is_none() {
        return Err(EOVERFLOW as u64);
    }
    if length.checked_add(PAGE_SIZE - 1).is_none() {
        return Err(ENOMEM as u64);
    }
    let thread_id = get_current_thread_id().ok_or(ErrorCode::NoSuchProcess as u64)?;
    let manager_guard = crate::process::manager();
    let (_pid, process) = manager_guard
        .as_ref()
        .and_then(|manager| manager.find_process_by_thread(thread_id))
        .ok_or(ErrorCode::NoSuchProcess as u64)?;
    let descriptor = process
        .fd_table
        .get(fd)
        .ok_or(crate::syscall::errno::EBADF as u64)?;
    let crate::ipc::FdKind::RegularFile(file) = &descriptor.kind else {
        return Err(ENODEV as u64);
    };
    if !descriptor.readable() {
        return Err(EACCES as u64);
    }
    let may_write = descriptor.writable();
    if kind != 2 && prot.contains(Protection::WRITE) && !may_write {
        return Err(EACCES as u64);
    }
    let snapshot = descriptor.try_snapshot().map_err(|error| error as u64)?;
    Ok((snapshot, file.open.node.clone(), may_write))
}

/// Populate through a transfer lease, then register under filesystem exclusion
/// in a short PROCESS_MANAGER section. Entries are installed by
/// faults, not here. If registration fails, the pages population read are
/// left for the filesystem service to retire.
///
/// `_description` is the request's descriptor, held until the binding is
/// published or refused: its write access counts in the file's writers, so a
/// close meanwhile cannot let an exec start sharing the file's pages
/// (ETXTBSY, docs/plans/e3-page-cache.md 10.3).
fn map_file(
    _description: crate::ipc::fd::FileDescriptor,
    handle: Arc<VNode>,
    thread_id: u64,
    root: u64,
    vma: Vma,
    pgoff: u64,
    may_write: bool,
) -> Result<(u64, bool), u64> {
    use crate::memory::file_map::{self, MapError};
    let object = handle.clone();
    let abandon = |errno: u64| {
        object.map.abandon_population();
        errno
    };
    // The descriptor's readahead state is the mapping's stream until the VMA
    // carries its own (docs/plans/e3-page-cache.md 8.1).
    let population = match &_description.kind {
        crate::ipc::FdKind::RegularFile(file) => {
            file_map::populate_stream(&handle, pgoff, vma.size() / PAGE_SIZE, &file.readahead)
        }
        _ => file_map::populate(&handle, pgoff, vma.size() / PAGE_SIZE),
    };
    let _population = population.map_err(|error: MapError| error.errno() as u64)?;
    // The set-ID clear changes the inode, so the refusals that can come
    // before it do: the population above, and room for the binding (the
    // caller reserved room for the VMA). It takes the filesystem lock, which
    // PROCESS_MANAGER may not hold, and it precedes publication, so no store
    // can reach the file first.
    handle
        .map
        .reserve_binding()
        .map_err(|_| abandon(ErrorCode::OutOfMemory as u64))?;
    if vma.flags.bits() & 3 != 2 && vma.prot.contains(Protection::WRITE) {
        drop_writer_privilege(&handle).map_err(|errno| abandon(errno))?;
    }
    let _binding = handle.map.allow_mapping_binding().map_err(|errno| abandon(errno as u64))?;
    let mut vma = Some(vma);
    let mut result = Err(ErrorCode::IoError as u64);
    let published = _population
        .publish(&mut |append_only| {
            result = (|| {
                let mut vma = vma.take().ok_or(ErrorCode::IoError as u64)?;
                if vma.flags.bits() & 3 != 2 && vma.prot.contains(Protection::WRITE) && append_only
                {
                    return Err(abandon(crate::syscall::errno::EACCES as u64));
                }
                let mut manager_guard = crate::process::manager_for_address_space(thread_id);
                let Some((pid, process)) = manager_guard
                    .as_mut()
                    .and_then(|manager| manager.find_address_space_by_thread_mut(thread_id))
                else {
                    return Err(abandon(ErrorCode::NoSuchProcess as u64));
                };
                if process
                    .page_table
                    .as_deref()
                    .map(|pt| pt.level_4_frame().start_address().as_u64())
                    != Some(root)
                {
                    return Err(abandon(ErrorCode::OutOfMemory as u64));
                }
                let (start, end) = (vma.start.as_u64(), vma.end.as_u64());
                let bind_errno = |error: &'static str| if error == file_map::ROOT_FROZEN {
                    crate::syscall::errno::EBUSY as u64
                } else if error == file_map::TEXT_BUSY {
                    crate::syscall::errno::ETXTBSY as u64
                } else {
                    ErrorCode::OutOfMemory as u64
                };
                // A running image refuses shared write authority before the
                // range is cleared, so a refused MAP_FIXED request leaves the
                // mapping it would replace. The gate keeps the answer until bind.
                let shared = vma.flags.bits() & 3 != 2;
                if let Err(error) = handle.map.refuse_text_busy(shared, may_write && !append_only) {
                    return Err(abandon(bind_errno(error)));
                }
                // Claimed before the range is cleared, so a frozen root's
                // refusal leaves the mapping a MAP_FIXED request would replace.
                let claim = if vma.flags.bits() & 3 != 2 && vma.prot.contains(Protection::WRITE) {
                    match file_map::claim_shared_write(&handle) {
                        Ok(claim) => Some(claim),
                        Err(error) => return Err(abandon(bind_errno(error))),
                    }
                } else {
                    None
                };
                // The binding is registered before the range is cleared,
                // covering no page until the clear has succeeded, so a refusal
                // of either leaves the mapping a MAP_FIXED request would
                // replace.
                let Some(page_table) = process.page_table.as_deref() else {
                    return Err(abandon(ErrorCode::OutOfMemory as u64));
                };
                let binding = match file_map::bind_pending(
                    handle.clone(),
                    pid,
                    page_table,
                    &vma,
                    pgoff,
                    may_write && !append_only,
                    claim,
                    false,
                ) {
                    Ok(binding) => binding,
                    Err(error) => return Err(abandon(bind_errno(error))),
                };
                if let Err(errno) =
                    clear_for_mapping(process, start, end, vma.prot, vma.flags, EmptyTables::Reclaim)
                {
                    drop(binding);
                    return Err(abandon(errno));
                }
                binding.cover(&vma);
                vma.backing = Some(binding);
                process.push_vma(vma);
                super::memory_advice::record_future(process, start, end);
                Ok((
                    start,
                    process.memory_locks.future && !process.memory_locks.onfault,
                ))
            })();
            result
                .as_ref()
                .map(|_| ())
                .map_err(|errno| Errno(*errno as i32))
        })
        .map_err(|errno| abandon(errno.into()));
    if result == Err(crate::syscall::errno::ETXTBSY as u64) {
        log::warn!("ETXTBSY: shared write mapping of a running image refused (ino {})", object.ino);
    }
    published?;
    result
}

/// A non-root caller's shared writable mapping of a file clears its set-ID
/// bits as that caller's write would (K4), before any store can reach it.
fn drop_writer_privilege(handle: &VNode) -> Result<(), u64> {
    let cred = crate::fs::permissions::Credentials::current(false)?;
    if cred.privileged() {
        return Ok(());
    }
    handle
        .filesystem
        .clear_mapping_privilege(handle)
        .map_err(Into::into)
}

/// errno for a failed munmap or mprotect of a file VMA: a range that does not
/// fit one VMA is EINVAL; running out of memory, or an entry whose custody
/// disagreed, is ENOMEM; write authority refused on a frozen root is EBUSY.
fn file_vma_errno(error: &'static str) -> u64 {
    match error {
        "Permission denied" => crate::syscall::errno::EACCES as u64,
        crate::memory::file_map::ROOT_FROZEN => crate::syscall::errno::EBUSY as u64,
        "Range spans more than one VMA" | "Split point outside the VMA" => {
            ErrorCode::InvalidArgument as u64
        }
        _ => ErrorCode::OutOfMemory as u64,
    }
}

/// mprotect's checks of `[addr, end_addr)` before any change: the range's
/// pages in VMAs (ENOMEM), each VMA allowing `prot` (EACCES), RLIMIT_DATA for the
/// private pages it makes writable (ENOMEM), and room for the two VMA splits
/// (ENOMEM). Returns how many file VMA parts the range has. PM held.
fn mprotect_check(
    process: &mut crate::process::Process,
    addr: u64,
    end_addr: u64,
    new_prot: Protection,
) -> Result<usize, u64> {
    let mut cursor = addr;
    let mut added_data = 0u64;
    let mut file_parts = 0usize;
    while cursor < end_addr {
        let Some(vma) = process
            .vmas
            .iter()
            .find(|v| v.start.as_u64() <= cursor && cursor < v.end.as_u64())
        else {
            return Err(super::errno::ENOMEM as u64);
        };
        if !crate::ipc::shmem::mprotect_allowed(vma, new_prot) {
            return Err(super::errno::EACCES as u64);
        }
        let next = vma.end.as_u64().min(end_addr);
        if vma.flags.contains(MmapFlags::PRIVATE)
            && !vma.prot.contains(Protection::WRITE)
            && new_prot.contains(Protection::WRITE)
        {
            added_data = added_data.saturating_add(next - cursor);
        }
        if vma.backing.is_some() {
            file_parts += 1;
        }
        cursor = next;
    }
    if added_data != 0
        && process.data_bytes().saturating_add(added_data)
            > process.limits.get(crate::process::limits::DATA).soft
    {
        return Err(super::errno::ENOMEM as u64);
    }
    process
        .vmas
        .try_reserve(2)
        .map_err(|_| super::errno::ENOMEM as u64)?;
    Ok(file_parts)
}

/// Syscall 10: mprotect - Change protection of memory region
///
/// Arguments:
/// - addr: Start address (must be page-aligned)
/// - length: Size of region (will be rounded up to page size)
/// - prot: New protection flags (PROT_READ=1, PROT_WRITE=2, PROT_EXEC=4)
///
/// Returns: 0 on success, negative errno on error
pub fn sys_mprotect(addr: u64, length: u64, prot: u32) -> SyscallResult {
    // A protection bit other than PROT_READ, PROT_WRITE and PROT_EXEC is
    // refused, as Linux refuses it.
    let Some(new_prot) = Protection::from_bits(prot) else {
        return SyscallResult::Err(ErrorCode::InvalidArgument as u64);
    };

    log::trace!(
        "sys_mprotect: addr={:#x} length={:#x} prot={:?}",
        addr,
        length,
        new_prot
    );

    // Validate addr is page-aligned
    if !is_page_aligned(addr) {
        log::warn!("sys_mprotect: address not page-aligned");
        return SyscallResult::Err(ErrorCode::InvalidArgument as u64);
    }

    // A zero length changes nothing and succeeds, as on Linux.
    if length == 0 {
        return SyscallResult::Ok(0);
    }

    // Round length up to page size. A length or end past the top of the
    // address space is ENOMEM, as on Linux.
    let Some(end_addr) = length
        .checked_add(PAGE_SIZE - 1)
        .and_then(|rounded| addr.checked_add(rounded & !(PAGE_SIZE - 1)))
    else {
        log::warn!("sys_mprotect: addr + length would overflow");
        return SyscallResult::Err(super::errno::ENOMEM as u64);
    };

    // Get current thread and process
    let current_thread_id = match get_current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_mprotect: No current thread in per-CPU data!");
            return SyscallResult::Err(ErrorCode::NoSuchProcess as u64);
        }
    };

    // Shared file mappings that may become writable clear their files' set-ID
    // bits under the filesystem lock, which PROCESS_MANAGER may not hold, and
    // before any store can reach them. The refusals that need no change come
    // first, in this section: the range's coverage, access and RLIMIT_DATA,
    // and room for the VMA splits and the file parts. The section that
    // changes the range checks them again, since another thread may have
    // changed it meanwhile.
    let mut plans = alloc::vec::Vec::new();
    let writers = {
        let mut manager_guard = crate::process::manager_for_address_space(current_thread_id);
        let Some((_, process)) = manager_guard
            .as_mut()
            .and_then(|manager| manager.find_address_space_by_thread_mut(current_thread_id))
        else {
            return SyscallResult::Err(ErrorCode::NoSuchProcess as u64);
        };
        let file_parts = match mprotect_check(process, addr, end_addr, new_prot) {
            Ok(file_parts) => file_parts,
            Err(errno) => return SyscallResult::Err(errno),
        };
        if plans.try_reserve(file_parts).is_err() {
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        }
        let mut writers = alloc::vec::Vec::new();
        if new_prot.contains(Protection::WRITE) {
            for vma in process.vmas.iter().filter(|v| v.start.as_u64() < end_addr && addr < v.end.as_u64()) {
                if vma.prot.contains(Protection::WRITE) {
                    continue;
                }
                if let Some(handle) = crate::memory::file_map::shared_writer(vma) {
                    if writers.try_reserve(1).is_err() {
                        return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
                    }
                    writers.push(handle);
                }
            }
        }
        writers
    };
    for handle in &writers {
        if let Err(errno) = drop_writer_privilege(handle) {
            return SyscallResult::Err(errno);
        }
    }

    let mut manager_guard = crate::process::manager_for_address_space(current_thread_id);
    let manager = match *manager_guard {
        Some(ref mut m) => m,
        None => {
            return SyscallResult::Err(ErrorCode::NoSuchProcess as u64);
        }
    };

    let (_pid, process) = match manager.find_address_space_by_thread_mut(current_thread_id) {
        Some(p) => p,
        None => {
            log::error!(
                "sys_mprotect: No process found for thread_id={}",
                current_thread_id
            );
            return SyscallResult::Err(ErrorCode::NoSuchProcess as u64);
        }
    };

    let file_parts = match mprotect_check(process, addr, end_addr, new_prot) {
        Ok(file_parts) => file_parts,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let crate::process::Process {
        vmas, page_table, id, ..
    } = process;
    let Some(page_table) = page_table.as_deref_mut() else {
        return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
    };
    let pid = id.as_u64();

    // Prepare: everything that can be refused runs before any protection
    // changes. Each file part is split out with its copies referenced and its
    // authority counted (file_map::protect_prepare). Each resident shared
    // copy-on-write page of another VMA gets its private copy now, which
    // keeps its contents: once a page loses WRITE, its CoW flag must not turn
    // a forbidden write into an allowed copy. A refusal undoes the file parts
    // prepared so far, so the PTEs, bindings and VMAs are as they were; the
    // private copies stay, unchanged in content.
    if plans.try_reserve(file_parts).is_err() {
        return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
    }
    let abandon = |plans: alloc::vec::Vec<crate::memory::file_map::ProtectPlan>,
                   vmas: &mut alloc::vec::Vec<Vma>| {
        for plan in plans.into_iter().rev() {
            plan.abandon(vmas);
        }
    };
    let mut cursor = addr;
    while cursor < end_addr {
        let Some(index) = vmas
            .iter()
            .position(|v| v.start.as_u64() <= cursor && cursor < v.end.as_u64())
        else {
            abandon(plans, vmas);
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        };
        let next = vmas[index].end.as_u64().min(end_addr);
        if vmas[index].backing.is_some() {
            match crate::memory::file_map::protect_prepare(vmas, page_table, cursor, next, new_prot) {
                // Room was reserved above for each file part.
                Ok(plan) => plans.push(plan),
                Err(error) => {
                    abandon(plans, vmas);
                    return SyscallResult::Err(file_vma_errno(error));
                }
            }
            cursor = next;
            continue;
        }
        let shm_private =
            vmas[index].shm.is_some() && vmas[index].flags.contains(MmapFlags::PRIVATE);
        let mut from = cursor;
        while let Some(page) = page_table.next_mapped_page(from, next) {
            from = page.start_address().as_u64() + PAGE_SIZE;
            if shm_private {
                continue;
            }
            let Some((_, old_flags)) = page_table.get_page_info(page) else {
                continue;
            };
            if crate::memory::process_memory::is_cow_page(old_flags)
                && !page_table.resolve_cow_write(page.start_address().as_u64(), pid)
            {
                abandon(plans, vmas);
                return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
            }
        }
        cursor = next;
    }

    // Commit: no step below allocates. The file parts take their new
    // protection, then each other VMA's pages and the VMA itself.
    for plan in plans {
        if let Err(error) =
            crate::memory::file_map::protect_commit(vmas, page_table, plan, new_prot)
        {
            return SyscallResult::Err(file_vma_errno(error));
        }
    }
    let root = page_table.level_4_frame().start_address().as_u64();
    let new_flags = crate::memory::anon_map::page_flags(new_prot);
    let mut cursor = addr;
    while cursor < end_addr {
        let Some(index) = vmas
            .iter()
            .position(|v| v.start.as_u64() <= cursor && cursor < v.end.as_u64())
        else {
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        };
        let next = vmas[index].end.as_u64().min(end_addr);
        if vmas[index].backing.is_some() {
            cursor = next;
            continue;
        }
        let (start, end) = (vmas[index].start.as_u64(), vmas[index].end.as_u64());
        let mut from = cursor;
        while let Some(page) = page_table.next_mapped_page(from, next) {
            from = page.start_address().as_u64() + PAGE_SIZE;
            match crate::ipc::shmem::protect_page(
                page_table,
                &vmas[index],
                page.start_address().as_u64(),
                new_prot,
            ) {
                Ok(true) => {
                    crate::memory::tlb::flush_user_page(root, page.start_address());
                    continue;
                }
                Ok(false) => {}
                Err(errno) => return SyscallResult::Err(errno),
            }
            if page_table.get_page_info(page).is_none() {
                continue;
            }
            if page_table.update_page_flags(page, new_flags).is_err() {
                return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
            }
            crate::memory::tlb::flush_user_page(root, page.start_address());
        }
        // Leave the untouched prefix/suffix with their original fault permissions.
        let prefix = (start < cursor)
            .then(|| vmas[index].piece(VirtAddr::new(start), VirtAddr::new(cursor)));
        let suffix =
            (next < end).then(|| vmas[index].piece(VirtAddr::new(next), VirtAddr::new(end)));
        vmas[index] = vmas[index].replacement_piece(VirtAddr::new(cursor), VirtAddr::new(next));
        vmas[index].prot = new_prot;
        // Room for these two was reserved above.
        if let Some(prefix) = prefix {
            vmas.insert(index + 1, prefix);
        }
        if let Some(suffix) = suffix {
            vmas.insert(index, suffix);
        }
        cursor = next;
    }

    SyscallResult::Ok(0)
}

/// Syscall 11: munmap - Unmap memory from process address space
///
/// Arguments:
/// - addr: Start address (must be page-aligned)
/// - length: Size to unmap (will be rounded up to page size)
///
/// Returns: 0 on success, negative errno on error
pub fn sys_munmap(addr: u64, length: u64) -> SyscallResult {
    log::trace!("sys_munmap: addr={:#x} length={:#x}", addr, length);

    // Validate addr is page-aligned
    if !is_page_aligned(addr) {
        log::warn!("sys_munmap: address not page-aligned");
        return SyscallResult::Err(ErrorCode::InvalidArgument as u64);
    }

    // Validate length
    if length == 0 {
        log::warn!("sys_munmap: length is 0");
        return SyscallResult::Err(ErrorCode::InvalidArgument as u64);
    }

    // Round length up to page size, refusing a length whose rounding or end
    // passes the top of the address space with EINVAL, as Linux refuses it.
    // Unchecked, the rounding wraps to zero in a release build
    // (`overflow-checks = false`), and so can `addr + length`.
    let Some(end_addr) = length
        .checked_add(PAGE_SIZE - 1)
        .and_then(|rounded| addr.checked_add(rounded & !(PAGE_SIZE - 1)))
    else {
        log::warn!("sys_munmap: addr + length would overflow");
        return SyscallResult::Err(ErrorCode::InvalidArgument as u64);
    };

    // Get current thread and process
    let current_thread_id = match get_current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_munmap: No current thread in per-CPU data!");
            return SyscallResult::Err(ErrorCode::NoSuchProcess as u64);
        }
    };

    let mut manager_guard = crate::process::manager_for_address_space(current_thread_id);
    let manager = match *manager_guard {
        Some(ref mut m) => m,
        None => {
            return SyscallResult::Err(ErrorCode::NoSuchProcess as u64);
        }
    };

    let (_pid, process) = match manager.find_address_space_by_thread_mut(current_thread_id) {
        Some(p) => p,
        None => {
            log::error!(
                "sys_munmap: No process found for thread_id={}",
                current_thread_id
            );
            return SyscallResult::Err(ErrorCode::NoSuchProcess as u64);
        }
    };

    match unmap_range(process, addr, end_addr, EmptyTables::Reclaim) {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// Unmap `[addr, end_addr)` (page-aligned) from `process`, splitting VMAs that
/// extend past either end, and drop the memory locks on it. A file VMA keeps
/// its binding for the parts outside the range, with their file offsets; the
/// parts inside are removed with their bindings. If an entry's custody
/// disagrees, that file VMA and its binding are kept and the error returned.
/// The refusals come before the first page or VMA is removed. PROCESS_MANAGER
/// held.
pub(crate) fn unmap_range(
    process: &mut crate::process::Process,
    addr: u64,
    end_addr: u64,
    tables: EmptyTables,
) -> Result<(), u64> {
    use crate::memory::file_map;

    // Reserve anonymous VMA splits before removing any pages.
    process
        .vmas
        .try_reserve(2)
        .map_err(|_| ErrorCode::OutOfMemory as u64)?;
    // Removing the locks on a middle range can split one interval.
    process.memory_locks.reserve_split()?;

    // Split the file VMAs that extend past either end of the range first:
    // those are the only splits, and so the only steps that allocate.
    let straddling = |vmas: &[Vma], at: u64| {
        vmas.iter()
            .find(|v| v.backing.is_some() && v.start.as_u64() < at && at < v.end.as_u64())
            .map(|v| (v.start.as_u64(), v.end.as_u64()))
    };
    let mut split_at_start = false;
    if let Some((_, end)) = straddling(&process.vmas, addr) {
        file_map::isolate(&mut process.vmas, addr, end.min(end_addr), 0)
            .map_err(file_vma_errno)?;
        split_at_start = true;
    }
    if let Some((start, _)) = straddling(&process.vmas, end_addr) {
        // A second VMA: the first split, if any, is joined back on refusal,
        // so a refused munmap leaves the VMAs and bindings as they were.
        if let Err(error) = file_map::isolate(&mut process.vmas, start.max(addr), end_addr, 0) {
            if split_at_start {
                let _ = file_map::rejoin(&mut process.vmas, addr);
            }
            return Err(file_vma_errno(error));
        }
    }
    let Some(page_table) = process.page_table.as_deref_mut() else {
        return Err(ErrorCode::OutOfMemory as u64);
    };
    // Refuse missing custody before any descriptor is removed. PM keeps the
    // table stable through the subsequent removal.
    if !page_table.can_unmap_range(addr, end_addr) {
        return Err(ErrorCode::OutOfMemory as u64);
    }
    // Every file VMA the range touches now lies inside it.
    let mut leaves = crate::memory::process_memory::LeafBatch::new();
    for index in 0..process.vmas.len() {
        let vma = &process.vmas[index];
        if vma.backing.is_some()
            && vma.start.as_u64() < end_addr
            && addr < vma.end.as_u64()
        {
            file_map::unmap(&process.vmas, index, page_table, &mut leaves)
                .map_err(file_vma_errno)?;
        }
    }

    let mut from = addr;
    while let Some(page) = page_table.next_mapped_page(from, end_addr) {
        from = page.start_address().as_u64() + PAGE_SIZE;
        match page_table.unmap_page_deferred(page) {
            Ok(leaf) => leaves.push(leaf),
            Err(_) => return Err(ErrorCode::OutOfMemory as u64),
        }
    }
    leaves.finish();
    let mut index = 0;
    while index < process.vmas.len() {
        let vma = &process.vmas[index];
        let (start, end) = (vma.start.as_u64(), vma.end.as_u64());
        if start >= end_addr || end <= addr {
            index += 1;
            continue;
        }
        let prefix = (start < addr).then(|| vma.piece(vma.start, VirtAddr::new(addr)));
        let suffix = (end_addr < end).then(|| vma.piece(VirtAddr::new(end_addr), vma.end));
        process.vmas.remove(index);
        for piece in suffix.into_iter().chain(prefix) {
            process.vmas.insert(index, piece);
            index += 1;
        }
        super::memory_common::MmapGaps::uncover(
            &mut process.mmap_gaps,
            start.max(addr),
            end.min(end_addr),
        );
    }

    // Leaf invalidation is finished, and the surviving VMAs now define the
    // floor/ceiling for empty table windows. The process manager keeps this
    // tree stable through unlink, walk-cache invalidation and allocator return.
    let floor = process
        .vmas
        .iter()
        .map(|vma| vma.end.as_u64())
        .filter(|end| *end <= addr)
        .max()
        .unwrap_or(0);
    let ceiling = process
        .vmas
        .iter()
        .map(|vma| vma.start.as_u64())
        .filter(|start| *start >= end_addr)
        .min()
        .unwrap_or(crate::memory::layout::USER_STACK_REGION_END);
    if tables == EmptyTables::Reclaim {
        page_table.reclaim_empty_tables(addr..end_addr, floor..ceiling);
    }

    process.memory_locks.remove(addr, end_addr);
    // A later mapping can use the range again. Placement searches down from the
    // mmap hint (`place_below_hint`), so a range freed above it brings the hint
    // back up to its end. The PID-1 suite runner's malloc maps each block; a
    // hint that only moved down visited fresh 2 MiB windows (#2729). Unmap used
    // to retain those windows' empty table frames until process exit. The
    // reclaim above now returns tables no surviving mapping uses on both
    // architectures; restoring the hint also permits reuse of the freed range.
    let region = crate::memory::vma::MMAP_REGION_START..=crate::memory::vma::MMAP_REGION_END;
    if region.contains(&addr) && region.contains(&end_addr) && end_addr > process.mmap_hint {
        process.mmap_hint = end_addr;
    }
    Ok(())
}

/// msync validates the complete virtual range before doing any filesystem
/// work. Only covered shared file ranges enter the snapshot; no mount guard
/// is acquired while PROCESS_MANAGER is held.
pub fn sys_msync(addr: u64, length: u64, flags: u32) -> SyscallResult {
    use super::errno::{EBUSY, EINVAL, EIO, ENOMEM};
    const MS_ASYNC: u32 = 1;
    const MS_INVALIDATE: u32 = 2;
    const MS_SYNC: u32 = 4;
    if !is_page_aligned(addr)
        || flags & !(MS_ASYNC | MS_INVALIDATE | MS_SYNC) != 0
        || flags & (MS_ASYNC | MS_SYNC) == (MS_ASYNC | MS_SYNC)
    {
        return SyscallResult::Err(EINVAL as u64);
    }
    let Some(length) = length
        .checked_add(PAGE_SIZE - 1)
        .map(|n| n & !(PAGE_SIZE - 1))
    else {
        return SyscallResult::Err(ENOMEM as u64);
    };
    let Some(end) = addr.checked_add(length) else {
        return SyscallResult::Err(ENOMEM as u64);
    };
    if length == 0 {
        return SyscallResult::Ok(0);
    }
    let mut ranges = alloc::vec::Vec::new();
    {
        let thread = match get_current_thread_id() {
            Some(thread) => thread,
            None => return SyscallResult::Err(ENOMEM as u64),
        };
        let guard = crate::process::manager();
        let Some((_, process)) = guard
            .as_ref()
            .and_then(|pm| pm.find_process_by_thread(thread))
        else {
            return SyscallResult::Err(ENOMEM as u64);
        };
        if flags & MS_INVALIDATE != 0 && process.memory_locks.overlaps(addr, end) {
            return SyscallResult::Err(EBUSY as u64);
        }
        let mut cursor = addr;
        while cursor < end {
            let Some(vma) = process
                .vmas
                .iter()
                .find(|vma| vma.start.as_u64() <= cursor && cursor < vma.end.as_u64())
            else {
                return SyscallResult::Err(ENOMEM as u64);
            };
            let stop = end.min(vma.end.as_u64());
            if vma.flags.bits() & 3 != 2 {
                if let Some(binding) = &vma.backing {
                    if ranges.try_reserve(1).is_err() {
                        return SyscallResult::Err(ENOMEM as u64);
                    }
                    match binding.sync_range(cursor, stop) {
                        Ok(range) => ranges.push(range),
                        Err(_) => return SyscallResult::Err(EIO as u64),
                    }
                }
            }
            cursor = stop;
        }
    }
    for (handle, first, last) in ranges {
        if flags & MS_SYNC == 0 {
            handle.map.request_writeback();
            continue;
        }
        let result = crate::memory::file_map::sync_range(&handle, first, last);
        if result.is_err() {
            return SyscallResult::Err(EIO as u64);
        }
    }
    SyscallResult::Ok(0)
}
