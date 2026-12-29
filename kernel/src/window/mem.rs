//! Window tree pages.
//!
//! Tree pages are shared memory mapped into the owner with window protections. GPU targets
//! hold pixel buffers separately in `gpu::window_targets`; pins retain tree memory while
//! captures copy it across a resize or destruction.
//!
//! The ring of io_setup(2) (`syscall::aio`) is such memory too, in a mapping that is an
//! ordinary shared one (`share`).

use alloc::{sync::Arc, vec::Vec};
use breengel_abi::errno::{EFAULT, EINTR, ENOMEM, ESRCH};

use crate::fs::attrs::{Kgid, Kuid};
use crate::ipc::shmem::{Frame, ShmObject};
use crate::memory::vma::Protection;
use crate::syscall::memory_common::PAGE_SIZE;

/// Bytes of one page: protection changes by whole pages.
pub const PAGE_BYTES: u64 = PAGE_SIZE;

/// Allocated tree memory.
pub struct Mem {
    obj: Arc<ShmObject>,
    frames: Vec<Frame>,
    len: u64,
}

impl core::fmt::Debug for Mem {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Mem").field("len", &self.len).finish()
    }
}

impl Mem {
    /// `len` bytes (rounded up to whole pages) of zeroed memory, every page resident.
    pub fn new(len: u64) -> Result<Arc<Mem>, i32> {
        let len = len.div_ceil(PAGE_SIZE).max(1) * PAGE_SIZE;
        let obj = ShmObject::new(len, 0o600, Kuid::ROOT, Kgid::ROOT).map_err(|_| ENOMEM)?;
        let pages = (len / PAGE_SIZE) as usize;
        let mut frames = Vec::new();
        frames.try_reserve_exact(pages).map_err(|_| ENOMEM)?;
        let mut mem = Mem {
            obj,
            frames,
            len,
        };
        for page in 0..pages as u64 {
            mem.obj.ensure_page(page * PAGE_SIZE).map_err(|_| ENOMEM)?;
            let frame = mem.obj.frame_at(page * PAGE_SIZE).ok_or(ENOMEM)?;
            mem.frames.push(frame);
        }
        Arc::try_new(mem).map_err(|_| ENOMEM)
    }

    /// The page is zero-initialized and held resident by Mem. Only reader status
    /// allocations use this view; their kernel updates are atomic.
    pub fn reader_state(&self) -> &breengel_abi::TreeReaderState {
        unsafe { &*self.page_ptr(0).cast::<breengel_abi::TreeReaderState>() }
    }

    /// Map the memory read-only into the caller as one tree reader, counted in `status`. A
    /// nonzero `grant` ties the mapping to that compositor claim (`revoke_claim`).
    pub fn map_reader(self: &Arc<Self>, status: Arc<Mem>, grant: u64) -> Result<u64, i32> {
        let lease = Arc::try_new(super::readers::Reader::attach(status, grant)).map_err(|_| ENOMEM)?;
        crate::ipc::shmem::map_window_reader(&self.obj, self.len, lease).map_err(|e| e as i32)
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    fn page_ptr(&self, page: usize) -> *mut u8 {
        let base = crate::memory::physical_memory_offset().as_u64();
        (base + self.frames[page].start_address().as_u64()) as *mut u8
    }

    /// Run `f` on each page-contiguous piece of `[offset, offset + len)`, which must lie in the
    /// memory, as (kernel pointer, bytes, offset into the range).
    fn chunks(&self, offset: u64, len: usize, mut f: impl FnMut(*mut u8, usize, usize)) {
        debug_assert!(offset + len as u64 <= self.len);
        let mut done = 0usize;
        while done < len {
            let at = offset + done as u64;
            let page = (at / PAGE_SIZE) as usize;
            let within = (at % PAGE_SIZE) as usize;
            let n = (PAGE_SIZE as usize - within).min(len - done);
            // SAFETY: the page is one of this memory's frames, held by `self`, and the
            // piece stays inside it.
            let ptr = unsafe { self.page_ptr(page).add(within) };
            f(ptr, n, done);
            done += n;
        }
    }

    /// The word at `offset`, a multiple of 4. A program that has the memory mapped changes
    /// it at any time.
    pub fn word(&self, offset: u64) -> &core::sync::atomic::AtomicU32 {
        assert!(offset % 4 == 0 && offset + 4 <= self.len);
        // SAFETY: the word lies in a page that `self` holds, and is aligned.
        unsafe { &*self.page_ptr((offset / PAGE_SIZE) as usize).add((offset % PAGE_SIZE) as usize).cast() }
    }

    /// Copy `src` to `offset` in the memory.
    pub fn write(&self, offset: u64, src: &[u8]) {
        self.chunks(offset, src.len(), |ptr, n, at| {
            // SAFETY: both ranges are valid for `n` bytes and do not overlap.
            unsafe { core::ptr::copy_nonoverlapping(src.as_ptr().add(at), ptr, n) }
        });
    }

    /// Whether any address space maps the memory.
    pub fn is_mapped(&self) -> bool {
        self.obj.attachments() != 0
    }

    /// Copy `dst.len()` bytes at `offset` out of the memory.
    pub fn read(&self, offset: u64, dst: &mut [u8]) {
        let base = dst.as_mut_ptr();
        self.chunks(offset, dst.len(), |ptr, n, at| {
            // SAFETY: both ranges are valid for `n` bytes and do not overlap.
            unsafe { core::ptr::copy_nonoverlapping(ptr, base.add(at), n) }
        });
    }
}

impl Drop for Mem {
    fn drop(&mut self) {
        for frame in self.frames.drain(..) {
            crate::ipc::shmem::release_frame(frame);
        }
    }
}

fn current_thread() -> Result<u64, i32> {
    crate::syscall::memory_common::get_current_thread_id().ok_or(ESRCH)
}

/// Map `mem` into the calling process, read-write or read-only. ENOMEM past `RLIMIT_AS`.
pub fn map(mem: &Mem, writable: bool) -> Result<u64, i32> {
    crate::ipc::shmem::map_window(&mem.obj, mem.len, writable).map_err(|e| e as i32)
}

/// Map `mem` into the calling process as mmap(2) maps shared memory: a child of fork(2)
/// has it too, and mprotect(2) and mremap(2) take it.
pub fn share(mem: &Mem) -> Result<u64, i32> {
    crate::ipc::shmem::map_shared(&mem.obj, mem.len).map_err(|e| e as i32)
}

/// Whether the first byte of `mem` is mapped at `start`.
pub fn starts_at(mem: &Mem, start: u64, vmas: &crate::memory::vma_index::VmaIndex) -> bool {
    vmas.find(start).is_some_and(|vma| is_piece_of(vma, mem, start))
}

/// Whether `vma` is a piece of the mapping of `mem` placed at `start`: the whole
/// mapping, or what is left of it after the owner unmapped part of it (or mapped over part
/// of it). Every piece keeps its place, `vma.start - vma.shm_offset == start`.
fn is_piece_of(vma: &crate::memory::vma::Vma, mem: &Mem, start: u64) -> bool {
    vma.start.as_u64().checked_sub(vma.shm_offset) == Some(start)
        && vma.shm.as_ref().is_some_and(|m| Arc::ptr_eq(m.object(), &mem.obj))
}

/// Bytes of `mem` that no piece of its window mapping at `start` in `vmas` maps any more.
pub fn unmapped_len(mem: &Mem, start: u64, vmas: &crate::memory::vma_index::VmaIndex) -> u64 {
    let mapped: u64 = vmas.overlapping(start, start + mem.len).filter(|v| is_piece_of(v, mem, start)).map(|v| v.size()).sum();
    mem.len.saturating_sub(mapped)
}

/// Remove what is left of the calling process's mapping of `mem` at `start`: every piece of
/// it. A range the process unmapped itself, or reused for another mapping, is left alone.
pub fn unmap(mem: &Mem, start: u64) {
    if current_thread().is_err() {
        return;
    }
    // The calling thread's address space, under its mapping lock (E2.8).
    let Some(space) = crate::memory::address_space::current() else {
        return;
    };
    let process = &mut space.change_current();
    loop {
        let range = process.mapping.vmas
            .overlapping(start, start + mem.len)
            .find(|v| is_piece_of(v, mem, start))
            .map(|v| (v.start.as_u64(), v.end.as_u64()));
        let Some((from, to)) = range else { return };
        if crate::syscall::mmap::unmap_range(
            process,
            from,
            to,
            crate::syscall::mmap::EmptyTables::Reclaim,
        )
        .is_err()
        {
            return;
        }
    }
}

/// Remove the pages any address space has faulted in through tree mappings made with claim
/// `grant`, which has ended. The walk covers each process's space, not only the holder's: a process that shares
/// the holder's space without being in its thread group (`clone` with `CLONE_VM` alone) keeps
/// that space after the holder exits or execs. The rows are taken in PID order, 16 at a time,
/// as `ipc::shmem`'s resize walker takes them, and pages are removed 64 at a time with the
/// space's locks dropped between batches; a fault cannot put one back, because
/// `ipc::shmem::resolve_page` refuses an ended reader (`readers::Reader::ended`) under the same
/// page-table lock. Window mappings are not copied by fork, so a fork still forming holds no such page.
/// No registry lock or PROCESS_MANAGER held.
pub fn revoke_claim(grant: u64) {
    use crate::memory::address_space::AddressSpace;
    use crate::memory::process_memory::Revoked;
    const SPACES: usize = 16;
    const PAGES: usize = 64;
    debug_assert!(!super::readers::grant_live(grant));
    // No mapping was made through this claim or a later one, so no page is left to remove
    // (root's claims, typically).
    if !super::readers::grant_used(grant) {
        return;
    }
    let mut walked = 0u64;
    loop {
        let mut batch: [Option<(u64, Arc<AddressSpace>)>; SPACES] = Default::default();
        let taken = crate::process::with_process_manager(|manager| {
            let mut taken = 0;
            for (pid, process) in manager.iter_processes() {
                if taken == SPACES {
                    break;
                }
                let pid = pid.as_u64();
                let Some(space) = process.address_space.as_ref() else { continue };
                if pid <= walked || batch[..taken].iter().flatten().any(|(_, seen)| Arc::ptr_eq(seen, space)) {
                    continue;
                }
                batch[taken] = Some((pid, space.clone()));
                taken += 1;
            }
            taken
        })
        .unwrap_or(0);
        if taken == 0 {
            return;
        }
        for (pid, space) in batch.iter().flatten() {
            while revoke_in(space, grant, PAGES) == PAGES {
                crate::task::scheduler::yield_current();
            }
            walked = walked.max(*pid);
        }
    }

    /// Remove up to `limit` pages of `space` mapped through `grant`: the count removed.
    fn revoke_in(space: &AddressSpace, grant: u64, limit: usize) -> usize {
        // Taken ahead of waiting writers, as a fault that cannot yield takes it: the exit
        // paths that end a claim may run where this CPU cannot be given up, and a writer
        // parked on it would not run while a reader waited for it here. A writer that
        // holds the lock holds it at a raised preemption depth and releases it.
        let mapping = loop {
            if let Some(mapping) = space.fault_mapping() {
                break mapping;
            }
            core::hint::spin_loop();
        };
        let mut tables = space.tables();
        let Some(table) = tables.table.as_deref_mut() else {
            return 0;
        };
        let mut removed = 0;
        for vma in mapping.vmas.iter() {
            let made_with_grant = vma.shm.as_ref()
                .and_then(|m| m.tree_reader.as_ref())
                .is_some_and(|reader| reader.grant() == grant);
            if !made_with_grant {
                continue;
            }
            let mut cursor = vma.start.as_u64();
            while let Some(page) = table.next_mapped_page(cursor, vma.end.as_u64()) {
                cursor = page.start_address().as_u64() + PAGE_SIZE;
                // A descriptor whose custody record disagrees is cleared and flushed by
                // `revoke_page` itself; either way no translation is left.
                if let Ok(Revoked::Leaf(leaf)) = table.revoke_page(page) {
                    leaf.flush().release();
                }
                removed += 1;
                if removed == limit {
                    return removed;
                }
            }
        }
        removed
    }
}

/// Make the calling process's mapping of `mem` at `start` writable or read-only.
pub fn protect(mem: &Mem, start: u64, writable: bool) -> Result<(), i32> {
    protect_range(mem, start, 0, mem.len, writable)
}

/// Make bytes `[offset, offset + len)` of the calling process's mapping of `mem` at `start`
/// writable or read-only, in every piece of the mapping that is left: the pieces are split at
/// the range's ends, pages already installed get the new protection at once on every CPU, and
/// later faults install them with it. ENOMEM, with nothing changed, when the split cannot be
/// recorded.
pub fn protect_range(mem: &Mem, start: u64, offset: u64, len: u64, writable: bool) -> Result<(), i32> {
    current_thread()?;
    let prot = if writable {
        Protection::from_bits_truncate(Protection::READ.bits() | Protection::WRITE.bits())
    } else {
        Protection::READ
    };
    let (lo, hi) = (start + offset, start + offset + len);
    let space = crate::memory::address_space::current().ok_or(ESRCH)?;
    let process = &mut space.change_current();
    let in_range = |v: &crate::memory::vma::Vma| {
        is_piece_of(v, mem, start) && v.start.as_u64() < hi && lo < v.end.as_u64() && v.prot != prot
    };
    // Each piece changed may leave a prefix and a suffix.
    let splits = process.mapping.vmas.overlapping(lo, hi).filter(|v| in_range(v)).map(|v| {
        usize::from(v.start.as_u64() < lo) + usize::from(hi < v.end.as_u64())
    }).sum();
    process.mapping.vmas.try_reserve(splits).map_err(|_| ENOMEM)?;
    let flags = crate::memory::anon_map::page_flags(prot);
    let vmas = &mut process.mapping.vmas;
    let mut part = vmas.first_overlap(lo);
    while let Some(id) = part {
        let vma = vmas.get(id);
        let (vstart, vend) = (vma.start.as_u64(), vma.end.as_u64());
        if vstart >= hi {
            break;
        }
        part = vmas.higher(id);
        if !in_range(vma) {
            continue;
        }
        let (from, to) = (vstart.max(lo), vend.min(hi));
        let page_table = process.tables.table.as_deref_mut().ok_or(ENOMEM)?;
        let mut at = from;
        while let Some(page) = page_table.next_mapped_page(at, to) {
            at = page.start_address().as_u64() + PAGE_SIZE;
            page_table.update_page_flags(page, flags).map_err(|_| ENOMEM)?;
            crate::syscall::memory_common::flush_tlb(page.start_address());
        }
        vmas.protect_anon(id, from, to, prot);
    }
    Ok(())
}

/// Check that every page of the user range `[addr, addr + len)` can be written by the
/// caller, without changing its contents: each page's first word in the range is exchanged
/// with itself. EFAULT names a range that would fault part way, so an op can refuse it before
/// it writes anything.
pub fn probe_writable(addr: u64, len: u64) -> Result<(), i32> {
    if len == 0 {
        return Ok(());
    }
    if addr == 0 || !crate::memory::layout::is_valid_user_range(addr, len as usize) {
        return Err(EFAULT);
    }
    let end = addr.checked_add(len).ok_or(EFAULT)?;
    let mut at = addr;
    while at < end {
        let word = at & !3;
        let value = crate::syscall::userptr::read_user_u32(word).map_err(|_| EFAULT)?;
        if !crate::syscall::userptr::cmpxchg_user_u32(word, value, value).map_err(|_| EFAULT)? {
            // Another store came between, so nothing was shown to be writable.
            if crate::task::park::kill_pending() {
                return Err(EINTR);
            }
            continue;
        }
        at = (at & !(PAGE_SIZE - 1)) + PAGE_SIZE;
    }
    Ok(())
}

/// Copy `len` bytes from the user range at `addr` into a new kernel vector.
pub fn copy_in(addr: u64, len: usize) -> Result<Vec<u8>, i32> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| ENOMEM)?;
    v.resize(len, 0);
    crate::syscall::userptr::read_user_bytes(v.as_mut_ptr(), addr, len).map_err(|_| EFAULT)?;
    Ok(v)
}

/// Copy `src` to the user range at `addr`.
pub fn copy_out(addr: u64, src: &[u8]) -> Result<(), i32> {
    if src.is_empty() {
        return Ok(());
    }
    crate::syscall::userptr::write_user_bytes(addr, src.as_ptr(), src.len()).map_err(|_| EFAULT)
}
