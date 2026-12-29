//! mremap(2): shrink, grow, or move a mapping of the calling process.
//!
//! A move takes page table entries, swap entries, memory locks, and the file
//! binding from the old addresses to the new ones. No page's bytes are read or
//! written. It runs in one mapping-lock section, so no other thread finds the
//! mapping half moved, in two parts: `Move::prepare` checks and takes all the
//! memory that the move needs, and may refuse with the mapping as it was;
//! `Move::commit` cannot fail.
//!
//! Only mappings in the mmap region grow or move. The program's own image, its
//! heap, and its stack are placed by exec, brk, and stack growth, and give
//! EFAULT, as do the windows' mappings and the framebuffer's, whose addresses
//! the kernel keeps elsewhere.

use super::errno::{EAGAIN, EFAULT, EINVAL, ENOMEM};
use super::memory_common::{
    is_page_aligned, place_below_hint, placement_pending, release_placement, MmapGaps, PAGE_SIZE,
};
use super::mmap::{unmap_range, within_limits, EmptyTables};
use super::SyscallResult;
use crate::ipc::shmem::MappingOrigin;
#[cfg(target_arch = "aarch64")]
use crate::memory::arch_stub::VirtAddr;
use crate::memory::address_space::SpaceMut;
use crate::memory::file_map::{self, Binding};
use crate::memory::layout::USER_STACK_REGION_END;
use crate::memory::swap::shadow::Room;
use crate::memory::vma::{user_pages, MmapFlags, RangeEnd, Vma, MMAP_REGION_END, MMAP_REGION_START};
use crate::memory::vma_index::{VmaId, VmaIndex};
use core::ops::Range;
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

const MAYMOVE: u64 = 1;
const FIXED: u64 = 2;
const DONTUNMAP: u64 = 4;

/// The call's arguments, checked and in whole pages.
struct Request {
    /// Empty for a second mapping of the shared pages from its start on.
    old: Range<u64>,
    length: u64,
    may_move: bool,
    /// MREMAP_FIXED's address.
    fixed: Option<u64>,
    /// MREMAP_DONTUNMAP.
    keep: bool,
}

impl Request {
    /// EINVAL for what mremap(2) lists under it, except that a private mapping
    /// has no second one (`remap`).
    fn new(old: u64, old_size: u64, new_size: u64, flags: u64, address: u64) -> Option<Self> {
        let whole = |size: u64| size.checked_next_multiple_of(PAGE_SIZE).filter(|&size| size <= USER_STACK_REGION_END);
        let (old_length, length) = (whole(old_size)?, whole(new_size)?);
        let (may_move, fixed, keep) = (flags & MAYMOVE != 0, flags & FIXED != 0, flags & DONTUNMAP != 0);
        if flags & !(MAYMOVE | FIXED | DONTUNMAP) != 0
            || !is_page_aligned(old)
            || length == 0
            || ((fixed || keep || old_length == 0) && !may_move)
            || (keep && old_length != length)
        {
            return None;
        }
        let old = user_pages(old, old_length)?;
        if fixed {
            // As for mmap's MAP_FIXED, a place outside the mmap region is refused.
            let end = address.checked_add(length)?;
            let inside = address >= MMAP_REGION_START && end <= MMAP_REGION_END;
            // An old size of 0 still names the mapping by its first page, which
            // clearing the target must leave in place.
            let source = old.start..old.end.max(old.start + PAGE_SIZE);
            if !is_page_aligned(address) || !inside || (address < source.end && source.start < end) {
                return None;
            }
        }
        Some(Self { old, length, may_move, fixed: fixed.then_some(address), keep })
    }
}

/// Where the mapping is now, and the part of it to populate: what a locked
/// mapping gained.
type Remapped = (u64, Option<Range<u64>>);

pub fn sys_mremap(old: u64, old_size: u64, new_size: u64, flags: u64, address: u64) -> SyscallResult {
    let Some(request) = Request::new(old, old_size, new_size, flags, address) else {
        return SyscallResult::Err(EINVAL as u64);
    };
    let Some(space) = crate::memory::address_space::current() else {
        return SyscallResult::Err(EFAULT as u64);
    };
    let remapped = remap(&mut space.change_current(), &request);
    match remapped {
        Ok((start, populate)) => {
            if let Some(pages) = populate {
                // "The mremap() call will make a best effort to populate the
                // new area but will not fail with ENOMEM" (mremap(2)).
                let _ = super::memory_advice::populate(pages.start, pages.end);
            }
            SyscallResult::Ok(start)
        }
        Err(errno) => SyscallResult::Err(errno),
    }
}

fn remap(space: &mut SpaceMut<'_>, request: &Request) -> Result<Remapped, u64> {
    let Request { old, length, .. } = request;
    let (old, length) = (old.clone(), *length);
    let (stays, second) = (request.fixed.is_none() && !request.keep, old.is_empty());
    let id = space.mapping.vmas.containing(old.start).ok_or(EFAULT as u64)?;
    if second && !shared(space.mapping.vmas.get(id)) {
        return Err(EINVAL as u64);
    }
    let old_length = old.end - old.start;
    if stays && !second && length <= old_length {
        if length < old_length {
            unmap_range(space, old.start + length, old.end, EmptyTables::Reclaim)?;
        }
        return Ok((old.start, None));
    }

    join_alike(&mut space.mapping.vmas, id, old.end);
    let vma = space.mapping.vmas.get(id);
    let framebuffer = space.mapping.fb_mmap.is_some_and(|pane| vma.contains(VirtAddr::new(pane.user_addr)));
    if vma.end.as_u64() < old.end
        || old.start < MMAP_REGION_START
        || vma.end.as_u64() > MMAP_REGION_END
        || vma.reservation != 0
        || framebuffer
        || vma.shm.as_ref().is_some_and(|shm| shm.origin() == MappingOrigin::Window)
    {
        return Err(EFAULT as u64);
    }
    // No byte of the object may have an offset past off_t.
    let offset = match &vma.backing {
        Some(binding) => binding.index(old.start).ok_or(EFAULT as u64)?.saturating_mul(PAGE_SIZE),
        None => vma.shm_offset + old.start - vma.start.as_u64(),
    };
    if offset.saturating_add(length) > i64::MAX as u64 {
        return Err(EINVAL as u64);
    }

    // What the mapping gains is locked as the page before it is, and else by
    // MCL_FUTURE: "all pages which will become mapped" (mlockall(2)).
    let last = old.end.max(old.start + PAGE_SIZE) - PAGE_SIZE;
    let growth = space.tables.memory_locks.growth(last);
    let locked = growth.is_some();
    if stays && !second && vma.end.as_u64() == old.end && free(space, old.end, old.start + length) {
        let grown = old.end..old.start + length;
        let bytes = grown.end - grown.start;
        charge(space, id, bytes, if locked { bytes } else { 0 }, None)?;
        if locked {
            space.tables.memory_locks.reserve_split()?;
        }
        let mapping = &mut *space.mapping;
        MmapGaps::cover(&mut mapping.mmap_gaps, grown.start, grown.end);
        mapping.vmas.set_end(id, grown.end);
        let vma = mapping.vmas.get(id);
        if let Some(binding) = &vma.backing {
            binding.cover(vma);
        }
        mapping.note_size();
        if let Some(on_fault) = growth {
            space.tables.memory_locks.insert_reserved_as(grown.start, grown.end, on_fault)?;
        }
        // A page that is locked on fault is not to be present before.
        return Ok((old.start, (growth == Some(false)).then_some(grown)));
    }
    if !request.may_move {
        return Err(ENOMEM as u64);
    }
    Move::prepare(space, request, id, growth).map(|plan| plan.commit(space))
}

fn shared(vma: &Vma) -> bool {
    vma.flags.contains(MmapFlags::SHARED)
}

/// Whether the mapping has no object whose pages a fault could find again: its
/// page table entries are all that holds a shared mapping's pages then.
fn anonymous(vma: &Vma) -> bool {
    vma.backing.is_none() && vma.shm.is_none()
}

/// Whether a mapping can grow over `[start, end)`.
fn free(space: &SpaceMut<'_>, start: u64, end: u64) -> bool {
    end <= MMAP_REGION_END
        && space.mapping.overlapping_vma(start, end).is_none()
        && !placement_pending(space, start, end)
}

/// Make one VMA of `id` and those after it, up to `end`, where they are the
/// pieces of one mapping, or could be: mprotect and munlock leave a mapping in
/// pieces, and the caller knows of one.
fn join_alike(vmas: &mut VmaIndex, id: VmaId, end: u64) {
    let kind = |vma: &Vma| {
        let bits = MmapFlags::SHARED.bits() | MmapFlags::PRIVATE.bits() | MmapFlags::ANONYMOUS.bits();
        vma.flags.bits() & bits
    };
    while vmas.get(id).end.as_u64() < end {
        let Some(next) = vmas.higher(id) else { return };
        let (left, right) = (vmas.get(id), vmas.get(next));
        let at = left.end.as_u64();
        if right.start.as_u64() != at
            || left.prot != right.prot
            || left.noexec != right.noexec
            || kind(left) != kind(right)
            || left.reservation != 0
            || right.reservation != 0
        {
            return;
        }
        let alike = match (&left.shm, &right.shm) {
            (None, None) => left.backing.is_some() == right.backing.is_some(),
            (Some(a), Some(b)) => {
                alloc::sync::Arc::ptr_eq(a.object(), b.object())
                    && a.origin() == b.origin()
                    && a.may_write() == b.may_write()
                    && left.shm_offset + left.size() == right.shm_offset
            }
            _ => false,
        };
        if !alike {
            return;
        }
        if left.backing.is_some() {
            if file_map::rejoin(vmas, at).is_err() {
                return;
            }
        } else {
            let end = vmas.remove(next).end.as_u64();
            vmas.set_end(id, end);
        }
    }
}

/// The limits, for a mapping that gains `bytes`: RLIMIT_AS and RLIMIT_DATA
/// (ENOMEM), and, where it locks `locked` bytes more, RLIMIT_MEMLOCK (EAGAIN).
/// What a move replaces at `target` no longer counts.
fn charge(space: &SpaceMut<'_>, id: VmaId, bytes: u64, locked: u64, target: Option<Range<u64>>) -> Result<(), u64> {
    if bytes == 0 {
        return Ok(());
    }
    let target = target.unwrap_or(0..0);
    let vma = space.mapping.vmas.get(id);
    let covered = space.mapping.vmas.covered_bytes(target.start, target.end);
    if !within_limits(space, bytes, covered, vma.prot, vma.flags) {
        return Err(ENOMEM as u64);
    }
    if locked != 0 {
        let locks = &space.tables.memory_locks;
        let freed = target.end - target.start - locks.additional(target.start, target.end);
        super::memory_advice::check_limit(space.privileged, space.mapping.caller_limits(), locks, locked.saturating_sub(freed))
            .map_err(|_| EAGAIN as u64)?;
    }
    Ok(())
}

/// A move that nothing can refuse any more.
struct Move {
    old: Range<u64>,
    new: Range<u64>,
    /// The old mapping stays: DONTUNMAP, or a second mapping of its pages.
    keep: bool,
    /// The part of the old mapping whose page table entries the new one takes.
    entries: Range<u64>,
    /// The new mapping gets entries of its own for the same pages, and the old
    /// one keeps its: both show the memory, and nothing else holds it.
    copies: bool,
    swapped: Room,
    /// The new mapping's side of a file, where the old mapping stays.
    binding: Option<Binding>,
    /// The part of the new mapping to lock, beside the locks that move there,
    /// and whether on fault.
    lock: Range<u64>,
    on_fault: bool,
}

impl Move {
    fn prepare(space: &mut SpaceMut<'_>, request: &Request, id: VmaId, growth: Option<bool>) -> Result<Self, u64> {
        let (old, length) = (request.old.clone(), request.length);
        let second = old.is_empty();
        let keep = request.keep || second;
        let target = request.fixed.map(|start| start..start + length);
        let vma = space.mapping.vmas.get(id);
        let copies = keep && shared(vma) && anonymous(vma);
        let end = if second { vma.end.as_u64() } else { old.end };
        // A second mapping of an object's pages finds them as it is touched.
        let entries = old.start..if second && !copies { old.start } else { end.min(old.start + length) };
        // Clearing the target would take the pages that it is to show.
        if target.as_ref().is_some_and(|target| target.start < entries.end && entries.start < target.end) {
            return Err(EINVAL as u64);
        }
        let old_length = old.end - old.start;
        let gained = if keep { length } else { length.saturating_sub(old_length) };
        // MREMAP_DONTUNMAP takes the old mapping's locks along; under
        // MCL_FUTURE the rest of the new mapping is locked too.
        let locks = &space.tables.memory_locks;
        let locked = growth.is_some();
        let whole = second || (keep && locks.future);
        // A mapping that keeps its size gains nothing: that rest is new.
        let on_fault = if keep && !second { locks.onfault } else { growth == Some(true) };
        let lock = match (locked, whole) {
            (false, _) => 0,
            (true, true) => length - (old_length - locks.additional(old.start, old.end)),
            (true, false) => length.saturating_sub(old_length),
        };
        charge(space, id, gained, lock, target.clone())?;

        let hint = space.mapping.mmap_hint;
        let start = match request.fixed {
            Some(start) => start,
            None => place_below_hint(space, length).ok_or(ENOMEM as u64)?,
        };
        let new = start..start + length;
        let lock = match (locked, whole) {
            (false, _) => new.end,
            (true, true) => new.start,
            (true, false) => new.start + old_length.min(length),
        }..new.end;
        let plan = Self { old, new, keep, entries, copies, swapped: Room::default(), binding: None, lock, on_fault };
        plan.reserve(space, target.is_some()).inspect_err(|_| {
            if target.is_none() {
                let (start, end) = (start, start + length);
                release_placement(space, start, end);
                space.mapping.mmap_hint = hint;
                let bounds = space.mapping.vmas.hole_bounds(start, end, USER_STACK_REGION_END);
                if let Some(table) = space.tables.table.as_deref_mut() {
                    table.reclaim_empty_tables(start..end, bounds);
                }
            }
        })
    }

    /// Take the memory that the move needs, and clear its fixed target last:
    /// each refusal comes before the first change.
    fn reserve(mut self, space: &mut SpaceMut<'_>, fixed: bool) -> Result<Self, u64> {
        let no_memory = |_| ENOMEM as u64;
        let SpaceMut { mapping, tables, .. } = &mut *space;
        let tables = &mut **tables;
        let old = self.old.clone();
        // The new mapping, two parts of the old one around the moved one, and
        // two of the ones that a fixed target is cut from.
        mapping.vmas.try_reserve(5).map_err(|_| ENOMEM as u64)?;
        tables.memory_locks.reserve_relocation(old.clone())?;
        let table = tables.table.as_deref_mut().ok_or(ENOMEM as u64)?;
        if !table.can_unmap_range(old.start, old.end) {
            return Err(ENOMEM as u64);
        }
        table.prepare_move(self.entries.clone(), self.new.start).map_err(no_memory)?;
        self.swapped = table
            .swapped
            .room_to_shift(self.entries.start, self.entries.end, self.new.start)
            .map_err(|_| ENOMEM as u64)?;

        let id = mapping.vmas.containing(old.start).ok_or(EFAULT as u64)?;
        let vma = mapping.vmas.get(id);
        let cuts = (vma.start.as_u64() < old.start, old.end < vma.end.as_u64());
        let mut isolated = false;
        if let Some(binding) = &vma.backing {
            if self.keep {
                self.binding = Some(binding.second(old.start).map_err(no_memory)?);
            }
            if !old.is_empty() {
                file_map::isolate(&mut mapping.vmas, id, old.start, old.end, 0).map_err(no_memory)?;
                isolated = true;
            }
        }
        if fixed {
            if let Err(errno) = unmap_range(space, self.new.start, self.new.end, EmptyTables::Keep) {
                if isolated {
                    // The cuts are undone as unmap_range undoes its own.
                    if cuts.1 {
                        let _ = file_map::rejoin(&mut space.mapping.vmas, old.end);
                    }
                    if cuts.0 {
                        let _ = file_map::rejoin(&mut space.mapping.vmas, old.start);
                    }
                }
                return Err(errno);
            }
        }
        Ok(self)
    }

    fn commit(self, space: &mut SpaceMut<'_>) -> Remapped {
        let Self { old, new, keep, entries, copies, swapped, binding, lock, on_fault } = self;
        // Another thread's placement there is lost to a fixed mapping, as to mmap's.
        release_placement(space, new.start, new.end);
        let moved = entries.end - entries.start;
        let SpaceMut { mapping, tables, .. } = &mut *space;
        let (mapping, tables) = (&mut **mapping, &mut **tables);
        let table = tables.table.as_deref_mut().expect("the table that was prepared");
        let vmas = &mut mapping.vmas;
        let id = vmas.containing(old.start).expect("the mapping that was prepared");

        let mut vma = if keep {
            let source = vmas.get(id);
            let mut vma = source.piece(VirtAddr::new(old.start), source.end);
            vma.backing = binding;
            if let (Some(from), Some(to), false) = (&source.backing, &vma.backing, old.is_empty()) {
                // The private copies go with the pages.
                from.give_parked(to);
            }
            vma
        } else {
            let source = vmas.get(id);
            let exact = source.start.as_u64() == old.start && source.end.as_u64() == old.end;
            if !exact {
                // A file mapping was cut out before (`reserve`).
                let prot = source.prot;
                vmas.protect_anon(id, old.start, old.end, prot);
            }
            MmapGaps::uncover(&mut mapping.mmap_gaps, old.start, old.end);
            vmas.remove(id)
        };

        if copies {
            table.copy_leaves(entries.clone(), new.start);
        } else {
            table.move_leaves(entries.clone(), new.start);
            table.swapped.shift(entries.start, entries.end, new.start, swapped);
        }
        if !keep {
            // What a smaller size leaves out.
            table.drop_leaves(old.start + moved..old.end);
            table.swapped.clear(old.start + moved, old.end, crate::memory::swap::release);
        }

        vma.start = VirtAddr::new(new.start);
        vma.end = RangeEnd::new(new.end);
        vma.ahead = crate::memory::fault_ahead::FaultAhead::new();
        if let Some(binding) = &vma.backing {
            binding.move_to(new.start, (new.end - new.start) / PAGE_SIZE);
        }
        if let Some(shm) = &mut vma.shm {
            // shmdt(2) finds an attachment where its first byte is, or would be.
            shm.attach_at(new.start.wrapping_sub(vma.shm_offset));
        }
        mapping.push_vma(vma);
        if !keep {
            let bounds = mapping.vmas.hole_bounds(old.start, old.end, USER_STACK_REGION_END);
            table.reclaim_empty_tables(old.clone(), bounds);
            // As after munmap, placement may use the range again.
            mapping.mmap_hint = mapping.mmap_hint.max(old.end);
        }

        let start = new.start;
        tables.memory_locks.insert_reserved_as(lock.start, lock.end, on_fault).expect("room for the new part's lock");
        tables.memory_locks.relocate(old, new);
        (start, (!lock.is_empty() && !on_fault).then_some(lock))
    }
}
