//! Memory mapping system calls (mmap, munmap)
//!
//! This module implements mmap() and munmap() for mapping and unmapping
//! memory regions in userspace process address spaces.
//!
//! This module is architecture-independent - it uses conditional imports to support
//! both x86_64 and ARM64.

use crate::fs::{errno::Errno, vfs::VNode};
use crate::ipc::fd::{FdKind, FileDescriptor, OpenFileDescription, RegularFile};
use alloc::sync::Arc;
use core::ops::Range;
use crate::memory::vma::{user_pages, MmapFlags, Protection, RangeEnd, Vma};
use crate::syscall::{ErrorCode, SyscallResult};

// Conditional imports based on architecture
#[cfg(target_arch = "x86_64")]
use x86_64::{structures::paging::PageTableFlags, VirtAddr};

#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::{PageTableFlags, VirtAddr};

// Import common memory syscall helpers
use crate::syscall::memory_common::{
    allocate_zeroed_frames, get_current_thread_id, is_page_aligned, map_prepared_frames,
    place_below_hint, PAGE_SIZE,
};

extern crate alloc;

/// The whole-call trace's mark for stage `stage` of an mmap (`profile::calltrace`;
/// profile kernels only).
#[inline(always)]
fn mark(stage: u16) {
    #[cfg(all(feature = "profile", target_arch = "aarch64"))]
    crate::profile::calltrace::mark(stage);
    #[cfg(not(all(feature = "profile", target_arch = "aarch64")))]
    let _ = stage;
}

struct FileMapping {
    // The open description keeps its writer claim until publication completes.
    _description: Arc<OpenFileDescription>,
    file: Arc<RegularFile>,
    may_write: bool,
    noexec: bool,
}

enum MappingSource {
    Regular(FileMapping),
    Shm(Arc<dyn crate::ipc::object::IpcFile>),
}

/// The rust-lang libc crate's MAP_HUGETLB for x86_64 and aarch64 Linux.
const MAP_HUGETLB: u32 = 0x4_0000;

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
    fd: i32,
    offset: u64,
) -> SyscallResult {
    let prot = Protection::from_bits_truncate(prot);
    // mmap(2) MAP_HUGETLB: Breenix has no huge-page pool (K70 stub), so the
    // mapping fails once the length (EINVAL) and, without MAP_ANONYMOUS,
    // the descriptor (EBADF) have been checked: EPERM for a caller without
    // the privilege, else ENOMEM, as on a kernel whose pool is empty.
    let huge = flags & MAP_HUGETLB != 0;
    let refuse_huge = || match crate::fs::permissions::Credentials::current(false) {
        Ok(cred) => SyscallResult::Err(crate::fs::procfs::sysfs::huge_page_refusal(&cred)),
        Err(errno) => SyscallResult::Err(errno),
    };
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

    let file = if flags.contains(MmapFlags::ANONYMOUS) {
        if length == 0 {
            log::warn!("sys_mmap: length is 0");
            return SyscallResult::Err(ErrorCode::InvalidArgument as u64);
        }
        if huge {
            return refuse_huge();
        }
        None
    } else {
        match mapping_source(fd, length, prot, flags, offset) {
            Ok(_) if huge => return refuse_huge(),
            Ok(MappingSource::Regular(file)) => Some(file),
            Ok(MappingSource::Shm(file)) => {
                return crate::ipc::shmem::mmap_shm(file, addr, length, prot, flags, offset);
            }
            Err(errno) => {
                if length == 0 && errno == ErrorCode::InvalidArgument as u64 {
                    log::warn!("sys_mmap: length is 0");
                }
                return SyscallResult::Err(errno);
            }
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
    if flags.wants_first_2_gb() {
        return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
    }

    // The address space this thread runs on, without PROCESS_MANAGER (E2.8).
    let Some(address_space) = crate::memory::address_space::current() else {
        return SyscallResult::Err(ErrorCode::NoSuchProcess as u64);
    };
    mark(4);

    if !fixed && flags.bits() & 3 == 2 && !crate::memory::file_map::mmap_populates(flags.bits(), false) {
        if let Some(source) = &file {
            match map_lazy_private(
                source,
                &address_space,
                addr,
                length,
                prot,
                flags,
                offset / PAGE_SIZE,
            ) {
                Ok(Some(start)) => {
                    mark(20);
                    drop(file);
                    mark(21);
                    return SyscallResult::Ok(start);
                }
                Ok(None) => {}
                Err(errno) => return SyscallResult::Err(errno),
            }
        }
    }

    // Choose the region under the mapping lock, then release it: the frames
    // are allocated and zeroed with no lock held, and map_prepared_frames maps
    // them under the lock a chunk at a time, re-checking the region and the
    // page table in each section. The hint before this call chose an address
    // below it; a mapping that then fails gives the address back.
    let mut previous_hint = None;
    let (start_addr, end_addr, root, locks_future, prot) = {
        let space = &mut address_space.change_current();
        let noexec = file.as_ref().is_some_and(|source| source.noexec);
        let prot = prot.implied(!noexec && crate::memory::address_space::read_implies_exec());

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
            if noreplace && range_is_mapped(space, addr, end) {
                return SyscallResult::Err(crate::syscall::errno::EEXIST as u64);
            }
            // What the mapping replaces is not charged again.
            covered_bytes(space, addr, end)
        } else {
            (0, 0)
        };

        // Checked again against the live mappings where the VMA is installed.
        if !within_limits(space, length, (covered, covered_data), prot, flags) {
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        }

        // MAP_LOCKED or mlockall(MCL_FUTURE) locks the mapping, beside what
        // is locked already.
        let lock_bytes = if fixed {
            space.tables.memory_locks.additional(addr, addr + length)
        } else {
            length
        };
        let privileged = space.privileged;
        let crate::memory::address_space::SpaceMut { mapping, tables, .. } = &mut *space;
        if let Err(errno) =
            super::memory_advice::prepare_future_mapping(privileged, mapping, tables, flags, lock_bytes)
        {
            return SyscallResult::Err(errno);
        }

        // Otherwise a free, page-aligned hint is used as it is, and failing
        // that the mapping goes in the highest free range below the process's
        // mmap hint, whose floor is `MMAP_REGION_START` itself -- the same
        // constant `is_valid_user_range`'s mmap arm polices (#742).
        let start_addr = if fixed {
            addr
        } else if let Some(start) = free_hint(space, addr, length) {
            start
        } else {
            previous_hint = Some(space.mapping.mmap_hint);
            match place_below_hint(space, length) {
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

        if space.tables.table.is_none() {
            log::error!("sys_mmap: No page table for process!");
            super::memory_common::release_placement(space, start_addr, end_addr);
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        }
        // Room for the VMA and the pieces a replacement leaves, made before a
        // file mapping clears set-ID bits; clear_for_mapping reserves again,
        // which allocates only if another mapping used this room meanwhile.
        if space.mapping.vmas.try_reserve(3).is_err() {
            super::memory_common::release_placement(space, start_addr, end_addr);
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        }
        let Some(page_table) = space.tables.table.as_mut() else {
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        };

        let root = page_table.level_4_frame().start_address().as_u64();
        // Under mlockall(MCL_FUTURE) without MCL_ONFAULT the new mapping is
        // locked and populated: a file mapping populates before it publishes.
        let locks = &space.tables.memory_locks;
        (start_addr, end_addr, root, locks.future && !locks.onfault, prot)
    };

    let give_back = |errno: u64| {
        if let Some(hint) = previous_hint {
            restore_mmap_hint(&address_space, start_addr, hint);
        }
        SyscallResult::Err(errno)
    };

    if let Some(file) = file {
        return match map_file(
            &file,
            &address_space,
            root,
            Vma::new(
                VirtAddr::new(start_addr),
                RangeEnd::new(end_addr),
                prot,
                flags,
            ),
            offset / PAGE_SIZE,
            locks_future,
        ) {
            Ok((start, eager)) => {
                if eager {
                    let _ = super::memory_advice::populate(start, end_addr);
                }
                SyscallResult::Ok(start)
            }
            Err(errno) => give_back(errno),
        };
    }

    if is_private && !flags.contains(MmapFlags::POPULATE) {
        let mut guard = address_space.change_current();
        let vma = Vma::new(
            VirtAddr::new(start_addr),
            RangeEnd::new(end_addr),
            prot,
            flags,
        );
        if let Err(errno) =
            clear_for_mapping(&mut guard, start_addr, end_addr, prot, flags, EmptyTables::Reclaim)
        {
            drop(guard);
            return give_back(errno);
        }
        guard.push_vma(vma);
        let eager = super::memory_advice::record_mapping(&mut guard.tables, flags, start_addr, end_addr);
        drop(guard);
        if eager {
            let _ = super::memory_advice::populate(start_addr, end_addr);
        }
        return SyscallResult::Ok(start_addr);
    }

    let page_count = ((end_addr - start_addr) / PAGE_SIZE) as usize;
    let Some(frames) = allocate_zeroed_frames(page_count) else {
        log::error!("sys_mmap: OOM allocating {} frames", page_count);
        return give_back(ErrorCode::OutOfMemory as u64);
    };
    if prot.contains(Protection::EXEC) {
        crate::memory::anon_map::sync_for_execution(frames.iter().copied());
    }
    let vma = Vma::new(
        VirtAddr::new(start_addr),
        RangeEnd::new(end_addr),
        prot,
        flags,
    );
    // Pages another thread unmapped while they were installed stay unmapped,
    // as if it had unmapped them after this call returned.
    let populate = match map_prepared_frames(
        &address_space,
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
        let _ = super::memory_advice::populate(start_addr, end_addr);
    }

    SyscallResult::Ok(start_addr)
}

/// A failed mmap that took the address below `hint` gives it back, unless a
/// later mmap has already moved the hint on, and gives back its placement.
fn restore_mmap_hint(
    address_space: &crate::memory::address_space::AddressSpace,
    start: u64,
    hint: u64,
) {
    let space = &mut address_space.change_current();
    super::memory_common::release_placement(space, start, start + PAGE_SIZE);
    if space.mapping.mmap_hint == start {
        space.mapping.mmap_hint = hint;
    }
}

/// Whether any VMA of `process` overlaps `[start, end)`.
fn range_is_mapped(space: &crate::memory::address_space::SpaceMut<'_>, start: u64, end: u64) -> bool {
    space.mapping.vmas.overlapping(start, end).next().is_some()
}

/// The bytes of `[start, end)` that VMAs of `process` already cover, and how
/// many of those are private and writable (charged to RLIMIT_DATA).
fn covered_bytes(space: &crate::memory::address_space::SpaceMut<'_>, start: u64, end: u64) -> (u64, u64) {
    space.mapping.vmas.covered_bytes(start, end)
}

/// Whether a mapping of `length` bytes with `prot` and `flags` fits
/// `process`'s RLIMIT_AS and RLIMIT_DATA, given the bytes of the live mappings
/// it replaces and how many of those are private and writable (`covered`),
/// which are not charged again.
pub(super) fn within_limits(
    space: &crate::memory::address_space::SpaceMut<'_>,
    length: u64,
    covered: (u64, u64),
    prot: Protection,
    flags: MmapFlags,
) -> bool {
    space
        .mapped_bytes()
        .saturating_sub(covered.0)
        .saturating_add(length)
        <= space.mapping.caller_limits().get(crate::process::limits::AS).soft
        && !(flags.contains(MmapFlags::PRIVATE)
            && prot.contains(Protection::WRITE)
            && space
                .data_bytes()
                .saturating_sub(covered.1)
                .saturating_add(length)
                > space.mapping.caller_limits().get(crate::process::limits::DATA).soft)
}

/// The hint `addr`, rounded down to a page as Linux rounds it, if `length`
/// bytes there lie inside the mmap region with nothing mapped: a mapping made
/// without MAP_FIXED is placed exactly there, as Linux places it.
pub(crate) fn free_hint(space: &crate::memory::address_space::SpaceMut<'_>, addr: u64, length: u64) -> Option<u64> {
    let start = addr & !(PAGE_SIZE - 1);
    if start == 0 {
        return None;
    }
    let end = start.checked_add(length)?;
    (start >= crate::memory::vma::MMAP_REGION_START
        && end <= crate::memory::vma::MMAP_REGION_END
        && !range_is_mapped(space, start, end)
        && !super::memory_common::placement_pending(space, start, end))
    .then_some(start)
}

/// The filesystem can publish this binding from the open node, with no
/// transfer or eager population. Choose and install its address under one
/// mapping guard, while the filesystem still excludes changes to the file.
#[allow(clippy::too_many_arguments)]
fn map_lazy_private(
    source: &FileMapping,
    address_space: &crate::memory::address_space::AddressSpace,
    addr: u64,
    length: u64,
    prot: Protection,
    flags: MmapFlags,
    pgoff: u64,
) -> Result<Option<u64>, u64> {
    use crate::memory::file_map;
    use crate::syscall::errno::{EAGAIN, ENOMEM};

    let FileMapping { file, may_write, .. } = source;
    let handle = &file.open.node;
    let mut placed = None;
    let mut has_future_locks = false;
    let result = handle.filesystem.try_publish_lazy_private(handle, &mut |append_only| {
        mark(5);
        let space = &mut address_space.change_current();
        let prot = prot.implied(!source.noexec && crate::memory::address_space::read_implies_exec());
        mark(6);
        if space.tables.memory_locks.of_new(flags.contains(MmapFlags::LOCKED)).is_some() {
            has_future_locks = true;
            return Err(Errno(EAGAIN));
        }
        if !within_limits(space, length, (0, 0), prot, flags) {
            return Err(Errno(ENOMEM));
        }
        space.mapping.vmas.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        let hint = space.mapping.mmap_hint;
        let start = free_hint(space, addr, length)
            .or_else(|| place_below_hint(space, length))
            .ok_or(Errno(ENOMEM))?;
        let end = start + length;
        super::memory_common::release_placement(space, start, end);
        let mut vma = Vma::new(VirtAddr::new(start), RangeEnd::new(end), prot, flags);
        mark(7);
        let binding = space.tables.table.as_deref().and_then(|table| {
            file_map::bind(
                handle.clone(),
                crate::process::ProcessId::new(crate::memory::address_space::current_pid()),
                table,
                &vma,
                pgoff,
                *may_write && !append_only,
                None,
                false,
            ).ok()
        });
        let Some(binding) = binding else {
            space.mapping.mmap_hint = hint;
            return Err(Errno(ENOMEM));
        };
        mark(8);
        vma.file_name=file.name.clone(); vma.file_offset=pgoff*PAGE_SIZE;
        vma.noexec = source.noexec;
        vma.backing = Some(binding.through(source._description.mount_pin()));
        space.push_vma(vma);
        placed = Some(start);
        mark(9);
        Ok(())
    });
    mark(10);
    if has_future_locks {
        return Ok(None);
    }
    result.map_err(u64::from)?;
    Ok(placed)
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
/// reserved to push it and, under MAP_LOCKED or mlockall(MCL_FUTURE), to record its
/// lock (EAGAIN past RLIMIT_MEMLOCK). The mapping must fit RLIMIT_AS and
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
    space: &mut crate::memory::address_space::SpaceMut<'_>,
    start: u64,
    end: u64,
    prot: Protection,
    flags: MmapFlags,
    tables: EmptyTables,
) -> Result<(), u64> {
    // The range is published now, or refused: either way it is no longer a
    // placement waiting to be published.
    super::memory_common::release_placement(space, start, end);
    // A replacement removes VMAs and pushes up to two pieces of them.
    if space.mapping.vmas.try_reserve(3).is_err() {
        return Err(ErrorCode::OutOfMemory as u64);
    }
    let mapped = range_is_mapped(space, start, end);
    if mapped && flags.contains(MmapFlags::FIXED_NOREPLACE) {
        return Err(crate::syscall::errno::EEXIST as u64);
    }
    if mapped && !flags.contains(MmapFlags::FIXED) {
        return Err(ErrorCode::OutOfMemory as u64);
    }
    if !within_limits(
        space,
        end - start,
        if mapped { covered_bytes(space, start, end) } else { (0, 0) },
        prot,
        flags,
    ) {
        return Err(ErrorCode::OutOfMemory as u64);
    }
    // Under MAP_LOCKED or mlockall(MCL_FUTURE), room to record the new VMA's lock, which
    // the caller records once it has pushed the VMA.
    let additional = space.tables.memory_locks.additional(start, end);
    let privileged = space.privileged;
    {
        let crate::memory::address_space::SpaceMut { mapping, tables: locked, .. } = &mut *space;
        super::memory_advice::prepare_future_mapping(privileged, mapping, locked, flags, additional)?;
    }
    if !mapped {
        return Ok(());
    }
    unmap_range(space, start, end, tables)
}

/// Resolve and retain the request under one descriptor-table lookup. EBADF
/// precedes argument checks. Regular-file argument checks precede kind and
/// access errors; POSIX shared memory keeps its own validation order.
fn mapping_source(
    fd: i32,
    length: u64,
    prot: Protection,
    flags: MmapFlags,
    offset: u64,
) -> Result<MappingSource, u64> {
    let bad_fd = crate::syscall::errno::EBADF as u64;
    let thread_id = get_current_thread_id().ok_or(bad_fd)?;
    let manager = crate::process::manager();
    let (_, process) = manager
        .as_ref()
        .and_then(|manager| manager.find_process_by_thread(thread_id))
        .ok_or(bad_fd)?;
    let descriptor = process.fd_table.get_io(fd).ok_or(bad_fd)?;
    mark(1);
    if length == 0 {
        return Err(ErrorCode::InvalidArgument as u64);
    }
    if let Some(source) = crate::ipc::shmem::mmap_source(&descriptor, prot, flags) {
        return source.map(MappingSource::Shm);
    }
    mark(2);
    let source = file_mapping(&descriptor, length, prot, flags, offset)?;
    mark(3);
    Ok(MappingSource::Regular(source))
}

fn file_mapping(
    descriptor: &FileDescriptor,
    length: u64,
    prot: Protection,
    flags: MmapFlags,
    offset: u64,
) -> Result<FileMapping, u64> {
    use crate::syscall::errno::{EACCES, EINVAL, ENODEV, ENOMEM, EOVERFLOW, EPERM};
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
    let FdKind::RegularFile(file) = &descriptor.kind else {
        return Err(ENODEV as u64);
    };
    if !descriptor.readable() {
        return Err(EACCES as u64);
    }
    // mmap(2), EPERM: "The prot argument asks for PROT_EXEC but the mapped
    // area belongs to a file on a filesystem that was mounted no-exec."
    let noexec = descriptor.mount_flags().noexec;
    if prot.contains(Protection::EXEC) && noexec {
        return Err(EPERM as u64);
    }
    let may_write = descriptor.writable();
    if kind != 2 && prot.contains(Protection::WRITE) && !may_write {
        return Err(EACCES as u64);
    }
    Ok(FileMapping {
        _description: descriptor.open_description(),
        file: file.clone(),
        may_write,
        noexec,
    })
}

/// Populate through a transfer lease, then register under filesystem exclusion
/// in a short PROCESS_MANAGER section. Entries are installed by
/// faults, not here. If registration fails, the pages population read are
/// left for the filesystem service to retire.
///
/// The request holds its open description until the binding is
/// published or refused: its write access counts in the file's writers, so a
/// close meanwhile cannot let an exec start sharing the file's pages
/// (ETXTBSY, docs/plans/e3-page-cache.md 10.3). `locks_future` is whether
/// mlockall(MCL_FUTURE), without MCL_ONFAULT, held when mmap placed the
/// mapping (`file_map::mmap_populates`).
#[allow(clippy::too_many_arguments)]
fn map_file(
    source: &FileMapping,
    address_space: &Arc<crate::memory::address_space::AddressSpace>,
    root: u64,
    vma: Vma,
    pgoff: u64,
    locks_future: bool,
) -> Result<(u64, bool), u64> {
    use crate::memory::file_map::{self, MapError};
    let handle = &source.file.open.node;
    let may_write = source.may_write;
    let abandon = |errno: u64| {
        handle.map.abandon_population();
        errno
    };
    // The descriptor's readahead state is the mapping's stream until the VMA
    // carries its own (docs/plans/e3-page-cache.md 8.1).
    let stream = Some(&source.file.readahead);
    // Faults fill, so mmap creates the VMA only, unless the mapping asks for
    // its pages now (docs/plans/e3-page-cache.md 9.1).
    let eager = file_map::mmap_populates(vma.flags.bits(), locks_future);
    let population = file_map::populate_for_mmap(handle, pgoff, vma.size() / PAGE_SIZE, stream, eager);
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
        drop_writer_privilege(handle).map_err(|errno| abandon(errno))?;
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
                // The filesystem lock is held: the mapping lock comes after it.
                let process = &mut address_space.change_current();
                if process
                    .tables
                    .table
                    .as_deref()
                    .map(|pt| pt.level_4_frame().start_address().as_u64())
                    != Some(root)
                {
                    return Err(abandon(ErrorCode::OutOfMemory as u64));
                }
                let (start, end) = (vma.start.as_u64(), vma.end.as_u64());
                let bind_errno = |error: &'static str| if error == file_map::ROOT_FROZEN {
                    crate::syscall::errno::EBUSY as u64
                } else if error == file_map::STOPPED {
                    crate::syscall::errno::EROFS as u64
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
                    match file_map::claim_shared_write(handle) {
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
                let Some(page_table) = process.tables.table.as_deref() else {
                    return Err(abandon(ErrorCode::OutOfMemory as u64));
                };
                let binding = match file_map::bind_pending(
                    handle.clone(),
                    crate::process::ProcessId::new(crate::memory::address_space::current_pid()),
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
                vma.file_name = source.file.name.clone();
                vma.file_offset = pgoff * PAGE_SIZE;
                vma.noexec = source.noexec;
                vma.backing = Some(binding.through(source._description.mount_pin()));
                let flags = vma.flags;
                process.push_vma(vma);
                Ok((start, super::memory_advice::record_mapping(&mut process.tables, flags, start, end)))
            })();
            result
                .as_ref()
                .map(|_| ())
                .map_err(|errno| Errno(*errno as i32))
        })
        .map_err(|errno| abandon(errno.into()));
    if result == Err(crate::syscall::errno::ETXTBSY as u64) {
        log::warn!("ETXTBSY: shared write mapping of a running image or loop device file refused (ino {})", handle.ino);
    }
    published?;
    if source._description.updates_atime() {
        handle.filesystem.touch(handle, true);
    }
    result
}

/// A shared writable mapping by a caller without CAP_FSETID of a file clears its set-ID
/// bits as that caller's write would (K4), before any store can reach it. It ends the
/// file's capabilities, whoever maps it.
fn drop_writer_privilege(handle: &VNode) -> Result<(), u64> {
    crate::fs::vfs::capability::end(handle)?;
    let cred = crate::fs::permissions::Credentials::current(false)?;
    if !cred.clears_set_id() {
        return Ok(());
    }
    if handle.filesystem.getattr(handle.ino)?.attrs.mode & 0o6000 != 0 {
        crate::memory::oom::only_once();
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
        crate::memory::file_map::STOPPED => crate::syscall::errno::EROFS as u64,
        "Range spans more than one VMA" | "Split point outside the VMA" => {
            ErrorCode::InvalidArgument as u64
        }
        _ => ErrorCode::OutOfMemory as u64,
    }
}

/// mprotect's checks of `[addr, end_addr)` before any change: the range's
/// pages in VMAs (ENOMEM), each VMA allowing `new_prot` (EACCES: a file on a
/// noexec mount never becomes executable), RLIMIT_DATA for the
/// private pages it makes writable (ENOMEM), and room for the two VMA splits
/// (ENOMEM). Returns how many file VMA parts the range has. PM held.
fn mprotect_check(
    space: &mut crate::memory::address_space::SpaceMut<'_>,
    addr: u64,
    end_addr: u64,
    new_prot: Protection,
) -> Result<usize, u64> {
    let mut cursor = addr;
    let mut added_data = 0u64;
    let mut file_parts = 0usize;
    let vmas = &space.mapping.vmas;
    let mut part = vmas.first_overlap(addr);
    while cursor < end_addr {
        let Some(id) = part else {
            return Err(super::errno::ENOMEM as u64);
        };
        let vma = vmas.get(id);
        if vma.start.as_u64() > cursor {
            return Err(super::errno::ENOMEM as u64);
        }
        part = vmas.higher(id);
        if vma.noexec && new_prot.contains(Protection::EXEC) || !crate::ipc::shmem::mprotect_allowed(vma, new_prot) {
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
        && space.data_bytes().saturating_add(added_data)
            > space.mapping.caller_limits().get(crate::process::limits::DATA).soft
    {
        return Err(super::errno::ENOMEM as u64);
    }
    space.mapping.vmas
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

    // Round length up to page size. A range that passes the end of user
    // memory is ENOMEM, as on Linux.
    let Some(Range { end: end_addr, .. }) = user_pages(addr, length) else {
        log::warn!("sys_mprotect: the range passes the end of user memory");
        return SyscallResult::Err(super::errno::ENOMEM as u64);
    };

    // Shared file mappings that may become writable clear their files' set-ID
    // bits under the filesystem lock, which PROCESS_MANAGER may not hold, and
    // before any store can reach them. The refusals that need no change come
    // first, in this section: the range's coverage, access and RLIMIT_DATA,
    // and room for the VMA splits and the file parts. The section that
    // changes the range checks them again, since another thread may have
    // changed it meanwhile.
    let Some(address_space) = crate::memory::address_space::current() else {
        return SyscallResult::Err(ErrorCode::NoSuchProcess as u64);
    };
    let mut plans = alloc::vec::Vec::new();
    // Under READ_IMPLIES_EXEC a readable part gains execute permission, unless
    // its file is on a noexec mount.
    let reads_execute = crate::memory::address_space::read_implies_exec();
    let given = |vma: &Vma| new_prot.implied(reads_execute && !vma.noexec);
    let writers = {
        let process = &mut address_space.change_current();
        let file_parts = match mprotect_check(process, addr, end_addr, new_prot) {
            Ok(file_parts) => file_parts,
            Err(errno) => return SyscallResult::Err(errno),
        };
        if plans.try_reserve(file_parts).is_err() {
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        }
        let mut writers = alloc::vec::Vec::new();
        if new_prot.contains(Protection::WRITE) {
            for vma in process.mapping.vmas.overlapping(addr, end_addr) {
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

    let process = &mut address_space.change_current();
    let file_parts = match mprotect_check(process, addr, end_addr, new_prot) {
        Ok(file_parts) => file_parts,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let crate::memory::address_space::SpaceMut { mapping, tables, .. } = process;
    let vmas = &mut mapping.vmas;
    let Some(page_table) = tables.table.as_deref_mut() else {
        return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
    };
    let pid = crate::memory::address_space::current_pid();

    // Prepare: everything that can be refused runs before any protection
    // changes. Each file part is split out with its copies referenced and its
    // authority counted (file_map::protect_prepare). Each resident shared
    // copy-on-write page of another VMA gets its private copy now, which
    // keeps its contents: once a page loses WRITE, its CoW flag must not turn
    // a forbidden write into an allowed copy. So does a page of a private
    // mapping that gains WRITE while another process has its frame too. A refusal undoes the file parts
    // prepared so far, so the bindings and VMAs are as they were. The private
    // copies stay, unchanged in content, and may be writable already: after
    // ENOMEM, POSIX lets the protection of some pages have changed.
    if plans.try_reserve(file_parts).is_err() {
        return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
    }
    let abandon = |plans: alloc::vec::Vec<(crate::memory::file_map::ProtectPlan, Protection)>,
                   vmas: &mut crate::memory::vma_index::VmaIndex| {
        for (plan, _) in plans.into_iter().rev() {
            plan.abandon(vmas);
        }
    };
    let mut cursor = addr;
    let mut part = vmas.first_overlap(addr);
    while cursor < end_addr {
        let Some(index) = part else {
            abandon(plans, vmas);
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        };
        part = vmas.higher(index);
        let next = vmas.get(index).end.as_u64().min(end_addr);
        if vmas.get(index).backing.is_some() {
            let prot = given(vmas.get(index));
            match crate::memory::file_map::protect_prepare(vmas, index, page_table, cursor, next, prot) {
                // Room was reserved above for each file part.
                Ok(plan) => plans.push((plan, prot)),
                Err(error) => {
                    abandon(plans, vmas);
                    return SyscallResult::Err(file_vma_errno(error));
                }
            }
            cursor = next;
            continue;
        }
        let private = vmas.get(index).flags.contains(MmapFlags::PRIVATE);
        let shm_private = vmas.get(index).shm.is_some() && private;
        let gains_write = private
            && new_prot.contains(Protection::WRITE)
            && !vmas.get(index).prot.contains(Protection::WRITE);
        let mut from = cursor;
        while let Some(page) = page_table.next_mapped_page_under_mapping_lock(from, next) {
            from = page.start_address().as_u64() + PAGE_SIZE;
            if shm_private {
                continue;
            }
            let Some((_, old_flags)) = page_table.leaf_under_mapping_lock(page) else {
                continue;
            };
            let cow = crate::memory::process_memory::is_cow_page(old_flags);
            if (cow && !page_table.resolve_cow_write(page.start_address().as_u64(), pid))
                || (!cow && gains_write && !page_table.unshare_page(page, pid))
            {
                abandon(plans, vmas);
                return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
            }
        }
        cursor = next;
    }

    // Pages that gain execute permission are made safe to fetch from before
    // any entry changes (`anon_map::sync_for_execution`): the kernel zeroed
    // or copied each of them, or a fault mapped it ahead of itself, under a
    // protection without execute. This step does not allocate either.
    if new_prot.implied(reads_execute).contains(Protection::EXEC) {
        let table = &*page_table;
        let mut from = addr;
        crate::memory::anon_map::sync_for_execution(core::iter::from_fn(|| loop {
            let page = table.next_mapped_page_under_mapping_lock(from, end_addr)?;
            from = page.start_address().as_u64() + PAGE_SIZE;
            if let Some((frame, flags)) = table.leaf_under_mapping_lock(page) {
                if flags.contains(PageTableFlags::NO_EXECUTE) {
                    return Some(frame);
                }
            }
        }));
    }

    // Commit: no step below allocates. The file parts take their new
    // protection, then each other VMA's pages and the VMA itself.
    for (plan, prot) in plans {
        if let Err(error) =
            crate::memory::file_map::protect_commit(vmas, page_table, plan, prot)
        {
            return SyscallResult::Err(file_vma_errno(error));
        }
    }
    let root = page_table.level_4_frame().start_address().as_u64();
    let mut cursor = addr;
    let mut part = vmas.first_overlap(addr);
    while cursor < end_addr {
        let Some(index) = part else {
            return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
        };
        part = vmas.higher(index);
        let next = vmas.get(index).end.as_u64().min(end_addr);
        if vmas.get(index).backing.is_some() {
            cursor = next;
            continue;
        }
        let prot = given(vmas.get(index));
        let new_flags = crate::memory::anon_map::page_flags(prot);
        let mut from = cursor;
        while let Some(page) = page_table.next_mapped_page_under_mapping_lock(from, next) {
            from = page.start_address().as_u64() + PAGE_SIZE;
            match crate::ipc::shmem::protect_page(
                page_table,
                vmas.get(index),
                page.start_address().as_u64(),
                prot,
            ) {
                Ok(true) => {
                    crate::memory::tlb::flush_user_page(root, page.start_address());
                    continue;
                }
                Ok(false) => {}
                Err(errno) => return SyscallResult::Err(errno),
            }
            if page_table.leaf_under_mapping_lock(page).is_none() {
                continue;
            }
            if page_table.update_page_flags(page, new_flags).is_err() {
                return SyscallResult::Err(ErrorCode::OutOfMemory as u64);
            }
            crate::memory::tlb::flush_user_page(root, page.start_address());
        }
        // Leave the untouched prefix/suffix with their original fault permissions.
        vmas.protect_anon(index, cursor, next, prot);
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

    // Round length up to page size. A range that passes the end of user
    // memory is EINVAL (POSIX.1-2024 munmap); the page tables' walk would
    // go on into other entries there.
    let Some(Range { end: end_addr, .. }) = user_pages(addr, length) else {
        log::warn!("sys_munmap: the range passes the end of user memory");
        return SyscallResult::Err(ErrorCode::InvalidArgument as u64);
    };

    let Some(address_space) = crate::memory::address_space::current() else {
        return SyscallResult::Err(ErrorCode::NoSuchProcess as u64);
    };
    let space = &mut address_space.change_current();
    match unmap_range(space, addr, end_addr, EmptyTables::Reclaim) {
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
    space: &mut crate::memory::address_space::SpaceMut<'_>,
    addr: u64,
    end_addr: u64,
    tables: EmptyTables,
) -> Result<(), u64> {
    use crate::memory::file_map;

    // Reserve anonymous VMA splits before removing any pages.
    space.mapping.vmas
        .try_reserve(2)
        .map_err(|_| ErrorCode::OutOfMemory as u64)?;
    // Removing the locks on a middle range can split one interval.
    space.tables.memory_locks.reserve_split()?;

    // Split the file VMAs that extend past either end of the range first:
    // those are the only splits, and so the only steps that allocate.
    let straddling = |vmas: &crate::memory::vma_index::VmaIndex, at: u64| {
        let id = vmas.containing(at)?;
        let vma = vmas.get(id);
        (vma.backing.is_some() && vma.start.as_u64() < at)
            .then_some((id, vma.start.as_u64(), vma.end.as_u64()))
    };
    let mut split_at_start = false;
    if let Some((id, _, end)) = straddling(&space.mapping.vmas, addr) {
        file_map::isolate(&mut space.mapping.vmas, id, addr, end.min(end_addr), 0)
            .map_err(file_vma_errno)?;
        split_at_start = true;
    }
    if let Some((id, start, _)) = straddling(&space.mapping.vmas, end_addr) {
        // A second VMA: the first split, if any, is joined back on refusal,
        // so a refused munmap leaves the VMAs and bindings as they were.
        if let Err(error) = file_map::isolate(&mut space.mapping.vmas, id, start.max(addr), end_addr, 0) {
            if split_at_start {
                let _ = file_map::rejoin(&mut space.mapping.vmas, addr);
            }
            return Err(file_vma_errno(error));
        }
    }
    let Some(page_table) = space.tables.table.as_deref_mut() else {
        return Err(ErrorCode::OutOfMemory as u64);
    };
    // Refuse missing custody before any descriptor is removed. The locks keep the
    // table stable through the subsequent removal.
    if !page_table.can_unmap_range(addr, end_addr) {
        return Err(ErrorCode::OutOfMemory as u64);
    }
    // Every file VMA the range touches now lies inside it.
    let mut leaves = crate::memory::process_memory::LeafBatch::new();
    for vma in space.mapping.vmas.overlapping(addr, end_addr) {
        if vma.backing.is_some() {
            file_map::unmap(vma, page_table, &mut leaves).map_err(file_vma_errno)?;
        }
    }

    let clock_page = crate::time::user_clock::address();
    let mut from = addr;
    while let Some(page) = page_table.next_mapped_page(from, end_addr) {
        let page_addr = page.start_address().as_u64();
        from = page_addr + PAGE_SIZE;
        // The clock page has no VMA and remains mapped until space teardown.
        if clock_page != 0 && page_addr == clock_page {
            continue;
        }
        match page_table.unmap_page_deferred(page) {
            Ok(leaf) => leaves.push(leaf),
            Err(_) => return Err(ErrorCode::OutOfMemory as u64),
        }
    }
    leaves.finish();
    page_table.swapped.clear(addr, end_addr, crate::memory::swap::release);
    let mapping = &mut *space.mapping;
    let gaps = &mut mapping.mmap_gaps;
    mapping.vmas.unmap(addr, end_addr, |start, end| {
        super::memory_common::MmapGaps::uncover(gaps, start, end);
    });

    // Leaf invalidation is finished, and the surviving VMAs now define the
    // floor/ceiling for empty table windows. The locks held keep this
    // tree stable through unlink, walk-cache invalidation and allocator return.
    if tables == EmptyTables::Reclaim {
        let bounds = mapping.vmas.hole_bounds(addr, end_addr, crate::memory::layout::USER_STACK_REGION_END);
        page_table.reclaim_empty_tables(addr..end_addr, bounds);
    }

    space.tables.memory_locks.remove(addr, end_addr);
    // A later mapping can use the range again. Placement searches down from the
    // mmap hint (`place_below_hint`), so a range freed above it brings the hint
    // back up to its end. The PID-1 suite runner's malloc maps each block; a
    // hint that only moved down visited fresh 2 MiB windows (#2729). Unmap used
    // to retain those windows' empty table frames until space exit. The
    // reclaim above now returns tables no surviving mapping uses on both
    // architectures; restoring the hint also permits reuse of the freed range.
    let region = crate::memory::vma::MMAP_REGION_START..=crate::memory::vma::MMAP_REGION_END;
    if region.contains(&addr) && region.contains(&end_addr) && end_addr > space.mapping.mmap_hint {
        space.mapping.mmap_hint = end_addr;
    }
    Ok(())
}

/// msync validates the complete virtual range before doing any filesystem
/// work. Only covered shared file ranges enter the snapshot; no mount guard
/// is acquired while the mapping lock is held.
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
    let Some(Range { end, .. }) = user_pages(addr, length) else {
        return SyscallResult::Err(ENOMEM as u64);
    };
    if length == 0 {
        return SyscallResult::Ok(0);
    }
    let mut ranges = alloc::vec::Vec::new();
    {
        let Some(address_space) = crate::memory::address_space::current() else {
            return SyscallResult::Err(ENOMEM as u64);
        };
        let mapping = address_space.read();
        if flags & MS_INVALIDATE != 0 && address_space.tables().memory_locks.overlaps(addr, end) {
            return SyscallResult::Err(EBUSY as u64);
        }
        let mut cursor = addr;
        while cursor < end {
            let Some(vma) = mapping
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
