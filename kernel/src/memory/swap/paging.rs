//! Moving pages out to swap and back.

use super::areas::Entry;
use super::daemon::{ANY_ZONE, RETRY_NS};
use super::shadow::{hold_page, Spare};
use super::{read_page, release, write_page, AREAS, PAGE, PAGES_IN, PAGES_OUT};
use crate::block::BlockError;
use crate::memory::address_space::{current, AddressSpace, Mapping, Tables, FAULT_MEMORY_WAITS};
use crate::memory::anon_map;
#[cfg(target_arch = "aarch64")]
use crate::memory::arch_stub::{Page, PageTableFlags, PhysAddr, PhysFrame, Size4KiB, VirtAddr};
use crate::memory::fault_ahead::MAX_RUN;
use crate::memory::file_map::{Access, FaultOutcome};
use crate::memory::frame_allocator::{acquire_leaf_mapping, zone_of};
use crate::memory::oom;
use crate::memory::oom_score::LEAVING;
use crate::memory::process_memory::{make_cow_flags, LeafBatch, ProcessPageTable};
use crate::memory::vma::{MmapFlags, Protection, Vma};
use crate::signal::constants::{SIGBUS, SIGSEGV};
use crate::sync::ProgressEnd;
use crate::syscall::errno::{EINTR, EINVAL, EIO, ENOMEM};
use crate::task::park;
use core::ops::Range;
use core::sync::atomic::Ordering;
#[cfg(target_arch = "x86_64")]
use x86_64::{
    structures::paging::{Page, PageTableFlags, PhysFrame, Size4KiB},
    PhysAddr, VirtAddr,
};

/// The pages one batch writes, and the mapped pages it looks at to find them.
/// Both bound how long the address space's locks are held.
pub(super) const BATCH: usize = 32;
const LOOKS: usize = 512;
/// The descriptors one batch looks at, most of which can be empty.
const STEPS: usize = 32 * LOOKS;

/// A frame's bytes in the direct map.
fn bytes(number: u64) -> *mut [u8; PAGE as usize] {
    (crate::memory::physical_memory_offset() + number * PAGE).as_mut_ptr()
}

fn number(frame: PhysFrame<Size4KiB>) -> u64 {
    frame.start_address().as_u64() / PAGE
}

fn page_at(address: u64) -> Page<Size4KiB> {
    Page::containing_address(VirtAddr::new(address))
}

/// Whether a mapping's pages may go to swap: private memory with no file and no
/// shared object behind it, and no mmap still installing its pages.
fn swappable(vma: &Vma) -> bool {
    vma.flags.contains(MmapFlags::ANONYMOUS)
        && vma.flags.contains(MmapFlags::PRIVATE)
        && vma.backing.is_none()
        && vma.shm.is_none()
        && vma.reservation == 0
}

/// `LEAVING` counts a page for as long as this lives. A page can take the last slot,
/// and then nobody asks `swapd` for a pass. So it is counted before it has one:
/// whoever finds no slot left finds the count.
struct Counted;

impl Counted {
    fn new() -> Self {
        LEAVING.take(1);
        Self
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        LEAVING.settle(1);
    }
}

/// A page on its way to the device.
struct Out {
    entry: Entry,
    frame: u64,
    /// Where it was mapped.
    address: u64,
    _counted: Counted,
}

/// Pages taken out of an address space, on their way to the device. The batch
/// has the write's reference to each slot.
pub(super) struct Batch {
    /// The first `held`, oldest first.
    pages: [Option<Out>; BATCH],
    held: usize,
    /// The zones whose frames are wanted, a bit for each.
    pub zones: usize,
    /// No slot, or no memory to record a page with, was left for the last one.
    pub refused: bool,
    pub spare: Spare,
    /// The mapped pages looked at.
    pub looked: usize,
}

impl Drop for Batch {
    /// A page that was not written stays in the frame its slot names.
    fn drop(&mut self) {
        for out in self.pages.iter_mut().filter_map(Option::take) {
            release(out.entry);
        }
    }
}

impl Batch {
    pub fn new() -> Self {
        Self { pages: [const { None }; BATCH], held: 0, zones: ANY_ZONE, refused: false, spare: Spare::default(), looked: 0 }
    }

    /// Whether pages are left that the device had no memory to take. They are
    /// written first when `write` is called again.
    pub fn waiting(&self) -> bool {
        self.held != 0
    }

    /// Unmap pages in `range` that may go to swap, until the batch is full or
    /// enough were looked at, and give each a slot. No CPU can reach them
    /// afterwards. Returns where to go on from. With `spare_used`, a page used
    /// since the last look is passed over once.
    ///
    /// The caller holds the mapping lock alone, and the page-table lock.
    pub fn fill(&mut self, mapping: &Mapping, tables: &mut Tables, range: Range<u64>, spare_used: bool) -> u64 {
        self.refused = false;
        let Tables { table: Some(table), memory_locks, .. } = tables else { return range.end };
        let mut leaves = LeafBatch::new();
        let mut at = range.start;
        let mut steps = STEPS;
        for _ in 0..LOOKS {
            if self.held == BATCH {
                break;
            }
            let page = match table.next_mapped_page_in_steps(at, range.end, &mut steps) {
                Ok(page) => page,
                Err(on) => {
                    at = on.min(range.end);
                    break;
                }
            };
            let address = page.start_address().as_u64();
            // A range whose pages must stay is passed in one step.
            let stays = match mapping.vmas.find(address) {
                Some(vma) if swappable(vma) => memory_locks.end_of(address),
                Some(vma) => Some(vma.end.as_u64()),
                None => Some(address + PAGE),
            };
            at = stays.unwrap_or(address + PAGE);
            self.looked += 1;
            if stays.is_some() {
                continue;
            }
            let Some((frame, flags)) = table.leaf_under_mapping_lock(page) else { continue };
            if flags.contains(PageTableFlags::NO_CACHE)
                || !table.owns_image_page(address)
                || self.zones & 1 << zone_of(frame.start_address().as_u64()) == 0
                || crate::memory::frame_metadata::frame_is_shared(frame)
                || (spare_used && table.take_accessed(page))
            {
                continue;
            }
            let counted = Counted::new();
            let Some(entry) = AREAS.lock().take(number(frame)) else {
                self.refused = true;
                break;
            };
            if table.swapped.insert(address, entry, &mut self.spare).is_err() {
                give_back(entry);
                self.refused = true;
                break;
            }
            let Ok(leaf) = table.unmap_page_deferred(page) else {
                table.swapped.remove(address);
                give_back(entry);
                continue;
            };
            leaves.push(leaf);
            self.keep(Out { entry, frame: number(frame), address, _counted: counted });
        }
        leaves.flush_keeping_frames();
        at
    }

    /// The areas, a bit for each, that pages are `waiting` for.
    pub fn short(&self) -> u32 {
        self.pages.iter().flatten().fold(0, |areas, out| areas | 1 << out.entry.area())
    }

    /// Leave the pages that are `waiting` to `late`, which is empty, to go on
    /// with other areas.
    pub fn set_aside(&mut self, late: &mut Self) {
        debug_assert!(!late.waiting());
        core::mem::swap(&mut self.pages, &mut late.pages);
        core::mem::swap(&mut self.held, &mut late.held);
    }

    /// Write the batch, with no lock held, and free the frames. Returns how
    /// many were freed. A device that has no memory for a page leaves it and
    /// the area's others `waiting`.
    pub fn write(&mut self) -> usize {
        let mut freed = 0;
        let mut short = 0u32;
        for index in 0..core::mem::take(&mut self.held) {
            let Some(out) = self.pages[index].take() else { continue };
            let Out { entry, frame, .. } = out;
            if short >> entry.area() & 1 != 0 {
                self.keep(out);
                continue;
            }
            let device = {
                let areas = AREAS.lock();
                let area = areas.get(entry.area()).expect("a slot in use keeps its area on");
                (!area.closed()).then(|| area.device.device.clone())
            };
            // An area being emptied, or one that failed, gets no more writes.
            let wrote = device.map(|device| {
                // SAFETY: the slot names the frame until `written` below, so it
                // is not freed. No page table maps it, and readers only copy.
                write_page(device.as_ref().as_ref(), entry.page(), unsafe { &*bytes(frame) })
            });
            if wrote == Some(Err(BlockError::OutOfMemory)) {
                short |= 1 << entry.area();
                self.keep(out);
                continue;
            }
            let mut areas = AREAS.lock();
            let written = (wrote == Some(Ok(()))).then(|| areas.written(entry));
            if matches!(wrote, Some(Err(_))) {
                // The slot keeps the frame, so the page is not lost.
                areas.set_failed(entry.area());
            }
            let left = areas.release(entry);
            drop(areas);
            if let Some(Err(error)) = wrote {
                log::error!("swap: a write failed ({error}); the area takes no more pages");
            }
            PAGES_OUT.fetch_add(u64::from(written.is_some()), Ordering::Relaxed);
            for frame in [written, left].into_iter().flatten() {
                // A process may have it back already.
                freed += usize::from(!super::is_shared(frame));
                super::free(frame);
            }
            // Its frame is free, so it is no longer counted.
            drop(out);
        }
        if freed != 0 {
            oom::note_freed();
        }
        freed
    }

    fn keep(&mut self, out: Out) {
        self.pages[self.held] = Some(out);
        self.held += 1;
    }

    /// Give up the writes still `waiting`, and say where their pages were.
    fn give_up(&mut self) -> [Option<u64>; BATCH] {
        self.held = 0;
        core::array::from_fn(|index| {
            self.pages[index].take().map(|out| {
                release(out.entry);
                out.address
            })
        })
    }
}

/// Undo `Areas::take` for a page that stays mapped, whose frame is not the
/// slot's to free.
fn give_back(entry: Entry) {
    let mut areas = AREAS.lock();
    let _still_mapped = areas.written(entry);
    for _ in 0..2 {
        let none = areas.release(entry);
        debug_assert!(none.is_none());
    }
}

/// madvise(2) MADV_PAGEOUT on the calling process's own pages in `range`: write
/// them to swap now. A page that cannot go stays, as the man page allows, and
/// one that the device had no memory for comes back. EINVAL when one is locked.
pub(crate) fn page_out_current(range: Range<u64>) -> Result<(), u64> {
    let space = current().ok_or(ENOMEM as u64)?;
    let mut batch = Batch::new();
    let mut from = range.start;
    while from < range.end {
        if park::kill_pending() {
            return Err(EINTR as u64);
        }
        batch.spare.fill();
        {
            let mut held = space.change_current();
            if held.tables.memory_locks.overlaps(from, range.end) {
                return Err(EINVAL as u64);
            }
            from = batch.fill(&held.mapping, &mut held.tables, from..range.end, false);
        }
        batch.write();
        if batch.refused || batch.waiting() {
            break;
        }
    }
    // `swapd` does not know of these. Left as they are, each would keep its
    // frame and a slot too. The slot lends the frame, so this takes no memory.
    let mut result = Ok(());
    for address in batch.give_up().into_iter().flatten() {
        result = result.and(bring_back(address).map(drop).map_err(Failed::errno));
    }
    result
}

/// Why a page could not be brought back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failed {
    NoMemory,
    /// The device did not give the page back.
    Io,
    Killed,
}

impl Failed {
    pub fn errno(self) -> u64 {
        match self {
            Self::NoMemory => ENOMEM as u64,
            Self::Io => EIO as u64,
            Self::Killed => EINTR as u64,
        }
    }
}

/// What a fault finds at an address when swap is on.
pub(crate) enum Found {
    /// The page is not in swap, and neither is any other in this range.
    NotSwapped(Range<u64>),
    Fault(FaultOutcome),
}

/// Look for a fault's page in swap. The caller holds the mapping lock shared.
/// `slot` takes the page to bring back once no lock is held. A fault that may
/// not wait has no `slot`, and gets SIGBUS, which a kernel copy turns into
/// EFAULT, as for an absent page of a file (`file_map::resolve_page`).
pub(crate) fn look(
    space: &AddressSpace,
    mapping: &Mapping,
    address: u64,
    access: Access,
    slot: Option<&mut Option<SwapIn>>,
) -> Found {
    let page = address & !(PAGE - 1);
    let tables = space.tables();
    let Some(swapped) = tables.table.as_deref().map(|table| &table.swapped) else {
        return Found::NotSwapped(0..u64::MAX);
    };
    // Below the page, only as far as a fault may map pages with it.
    let below = page.saturating_sub((MAX_RUN as u64 - 1) * PAGE);
    let start = if swapped.next(below, page).is_some() { page } else { below };
    let Some((first, entry)) = swapped.next(page, u64::MAX) else { return Found::NotSwapped(start..u64::MAX) };
    if first != page {
        return Found::NotSwapped(start..first);
    }
    let prot = mapping.vmas.find(address).map_or(Protection::NONE, |vma| vma.prot);
    Found::Fault(if !anon_map::permitted(prot, access) {
        FaultOutcome::Signal(SIGSEGV)
    } else if let Some(slot) = slot {
        *slot = SwapIn::hold(page, entry);
        if slot.is_some() { FaultOutcome::Resolved } else { FaultOutcome::OutOfMemory }
    } else {
        FaultOutcome::Signal(SIGBUS)
    })
}

/// How long a page is read again while its device has no memory for that. The page
/// is on the device, and a shortage passes.
const PATIENCE_NS: u64 = 30_000_000_000;

/// Wait for `swapd` to look for memory, as a fault without a frame does, and as
/// often.
fn wait_for_memory(waits: &mut u32) -> Result<(), Failed> {
    if *waits == FAULT_MEMORY_WAITS {
        return Err(Failed::NoMemory);
    }
    *waits += 1;
    let (passes, seen) = super::ask(BATCH, ANY_ZONE).ok_or(Failed::NoMemory)?;
    match passes.wait_past(seen) {
        ProgressEnd::Advanced | ProgressEnd::Woken if park::kill_pending() => Err(Failed::Killed),
        ProgressEnd::Advanced | ProgressEnd::Woken => Ok(()),
        ProgressEnd::Killed => Err(Failed::Killed),
        ProgressEnd::NoMemory | ProgressEnd::NotSleepable | ProgressEnd::Interrupted(_) => Err(Failed::NoMemory),
    }
}

/// A swapped page to bring back, with a reference to its slot, so the slot
/// holds this page for as long as the read takes.
pub(crate) struct SwapIn {
    page: u64,
    entry: Entry,
}

impl Drop for SwapIn {
    fn drop(&mut self) {
        release(self.entry);
    }
}

/// A frame no page table has yet.
struct NewFrame(PhysFrame<Size4KiB>);

impl Drop for NewFrame {
    fn drop(&mut self) {
        let _ = crate::memory::frame_allocator::deallocate_leaf_frame(self.0);
    }
}

/// A reference to a frame that a slot has.
struct Lent(PhysFrame<Size4KiB>);

impl Lent {
    /// The caller holds `AREAS`, so the slot still has the frame.
    fn new(frame: PhysFrame<Size4KiB>) -> Option<Self> {
        acquire_leaf_mapping(frame).ok().map(|_| Self(frame))
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        ProcessPageTable::release_owned_frame(self.0);
    }
}

/// A swapped page's bytes, to be mapped.
enum Page4K {
    /// The process's own copy.
    Own(NewFrame),
    /// The slot's, which other processes get too, so it is mapped
    /// copy-on-write.
    Lent(Lent),
}

impl SwapIn {
    /// Refused when the slot has as many references as it can count.
    pub fn hold(page: u64, entry: Entry) -> Option<Self> {
        // Not `then_some`: a value made and dropped would give one up.
        super::hold(entry).then(|| Self { page, entry })
    }

    /// The first page of `space` from `from` up that is in area `index`. The
    /// locks are given up now and then, as other areas' pages can be many.
    pub(super) fn next_of(space: &AddressSpace, from: &mut u64, index: usize) -> Result<Option<Self>, u64> {
        loop {
            let _mapping = space.read();
            let tables = space.tables();
            let Some(table) = tables.table.as_deref() else { return Ok(None) };
            for _ in 0..LOOKS {
                let Some((page, entry)) = table.swapped.next(*from, u64::MAX) else { return Ok(None) };
                *from = page + PAGE;
                if entry.area() == index {
                    return Self::hold(page, entry).map(Some).ok_or(ENOMEM as u64);
                }
            }
        }
    }

    /// Bring the page back into `space`, unless it has changed there meanwhile.
    /// The caller holds no VM lock and may sleep. `waits` counts the caller's
    /// waits for memory, and this adds its own (`FAULT_MEMORY_WAITS`).
    pub fn run(&self, space: &AddressSpace, waits: &mut u32) -> Result<(), Failed> {
        match self.fetch(waits) {
            Ok(page) => self.map(space, page),
            // The failure is this call's alone if the page is back.
            Err(Failed::NoMemory | Failed::Io) if !self.still_out(space) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Whether the page is still in this slot in `space`.
    fn still_out(&self, space: &AddressSpace) -> bool {
        let _mapping = space.read();
        let tables = space.tables();
        tables.table.as_deref().is_some_and(|table| table.swapped.get(self.page) == Some(self.entry))
    }

    /// A slot that still has the page in a frame, and that this page alone
    /// refers to, lends the frame, so a page whose write was given up needs no
    /// memory. While swapoff(2) empties the area, the first process to have a
    /// page back leaves it in the slot for the others. Each with a copy of its
    /// own could need many times the memory that the area has.
    fn fetch(&self, waits: &mut u32) -> Result<Page4K, Failed> {
        if let Some(lent) = self.lent() {
            return Ok(Page4K::Lent(lent));
        }
        let frame = loop {
            match anon_map::user_frame() {
                Some(frame) => break NewFrame(frame),
                None => wait_for_memory(waits)?,
            }
        };
        let mut until = None;
        loop {
            // Read before the attempt, so memory that comes free after it counts.
            let memory = oom::freed();
            let Err(error) = self.read(&frame) else { break };
            let now = super::now();
            if error != Failed::NoMemory || now >= *until.get_or_insert(now + PATIENCE_NS) {
                // This patience was the fault's last.
                *waits = FAULT_MEMORY_WAITS;
                return Err(error);
            }
            // `swapd` may help, but the device's own writes can be what it waits
            // for, and an area that is being emptied has no pass to wait for.
            let _ = super::ask(BATCH, ANY_ZONE);
            match memory.map(|(freed, seen)| freed.wait_past_by(seen, now + RETRY_NS)) {
                Some(ProgressEnd::Killed) => return Err(Failed::Killed),
                _ if park::kill_pending() => return Err(Failed::Killed),
                Some(ProgressEnd::Advanced | ProgressEnd::Woken) => {}
                // There was no memory to wait with. Others get the CPU even so.
                Some(ProgressEnd::NoMemory | ProgressEnd::NotSleepable | ProgressEnd::Interrupted(_)) | None => {
                    park::retry_pause()
                }
            }
        }
        let mut areas = AREAS.lock();
        // The page's reference and this one are two.
        if areas.draining() == Some(self.entry.area()) && areas.references(self.entry) > 2 {
            // Another process's swap-in may have been first.
            if areas.frame(self.entry).is_none() && acquire_leaf_mapping(frame.0).is_ok() {
                areas.refill(self.entry, number(frame.0));
                let lent = Lent::new(frame.0).ok_or(Failed::NoMemory);
                // The slot owns it now.
                core::mem::forget(frame);
                return lent.map(Page4K::Lent);
            }
        }
        Ok(Page4K::Own(frame))
    }

    /// The frame the slot has, if it is to be lent (`fetch`). The bytes in it do
    /// not change while the slot has it, as a process that writes to the page
    /// gets a copy. That takes a frame, so a page is not lent while its write is
    /// on the way.
    fn lent(&self) -> Option<Lent> {
        let mut areas = AREAS.lock();
        // The page's reference and this one are two.
        if areas.draining() != Some(self.entry.area()) && areas.references(self.entry) != 2 {
            return None;
        }
        let held = areas.frame(self.entry)?;
        Lent::new(PhysFrame::containing_address(PhysAddr::new(held * PAGE)))
    }

    /// Fill `frame` with the page: from the frame the slot still names, or from
    /// the device once the write has reached it.
    fn read(&self, frame: &NewFrame) -> Result<(), Failed> {
        // SAFETY: the frame is this call's alone until it is mapped.
        let into = unsafe { &mut *bytes(number(frame.0)) };
        let device = {
            let mut areas = AREAS.lock();
            if let Some(held) = areas.frame(self.entry) {
                // SAFETY: a slot gives its frame up under this lock.
                into.copy_from_slice(unsafe { &*bytes(held) });
                return Ok(());
            }
            areas.get(self.entry.area()).expect("a slot in use keeps its area on").device.device.clone()
        };
        read_page(device.as_ref().as_ref(), self.entry.page(), into).map_err(|error| match error {
            BlockError::OutOfMemory => Failed::NoMemory,
            // The device was not asked: a kill has this thread.
            BlockError::KillClaimed => Failed::Killed,
            _ => Failed::Io,
        })?;
        PAGES_IN.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Map the page where it was, if the address space still has it in this
    /// slot. Another fault may have brought it back first, or munmap(2) taken
    /// the range.
    fn map(&self, space: &AddressSpace, bytes: Page4K) -> Result<(), Failed> {
        let mapping = space.read();
        let mut tables = space.tables();
        let Some(table) = tables.table.as_deref_mut() else { return Ok(()) };
        if table.swapped.get(self.page) != Some(self.entry) {
            return Ok(());
        }
        let Some(vma) = mapping.vmas.find(self.page) else { return Ok(()) };
        let mut flags = anon_map::page_flags(vma.prot);
        let frame = match &bytes {
            Page4K::Own(frame) => frame.0,
            Page4K::Lent(lent) => {
                // mprotect(2) copies a lent page that could not be written
                // before it lets it be (`ProcessPageTable::unshare_page`).
                if flags.contains(PageTableFlags::WRITABLE) {
                    flags = make_cow_flags(flags);
                }
                lent.0
            }
        };
        if !flags.contains(PageTableFlags::NO_EXECUTE) {
            anon_map::sync_for_execution([frame]);
        }
        anon_map::order_frame_stores();
        // The process's page, though a PROT_NONE one has no user access.
        table.map_page_as(page_at(self.page), frame, flags, true).map_err(|_| Failed::NoMemory)?;
        if let Page4K::Own(frame) = bytes {
            // The page table owns it now. A lent one it has its own reference to.
            core::mem::forget(frame);
        }
        anon_map::publish_new_entries(self.page, 1);
        table.swapped.remove(self.page);
        drop(tables);
        drop(mapping);
        // The page table's own reference to the slot.
        release(self.entry);
        Ok(())
    }
}

/// Bring the calling process's page at `address` back if it is in swap, for a
/// system call that is about to use it where it may not wait. Whether it was.
pub(crate) fn bring_back(address: u64) -> Result<bool, Failed> {
    let Some(space) = current() else { return Ok(false) };
    let found = {
        let _mapping = space.read();
        let page = address & !(PAGE - 1);
        hold_page(
            space.tables(),
            |tables| tables.table.as_deref().map(|table| &table.swapped),
            page,
            |entry| SwapIn::hold(page, entry).ok_or(Failed::NoMemory),
        )
    };
    match found {
        Some(page) => page?.run(&space, &mut 0).map(|()| true),
        None => Ok(false),
    }
}
