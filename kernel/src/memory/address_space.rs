//! The kernel's address-space object (E2.8, docs/plans/e2-sleepable-contexts.md
//! §5.1): `address_space_core` bound to the process page table, the VMA set
//! and the kernel's CPU.
//!
//! Each row and each thread that runs on an address space holds an `Arc` to
//! it. A thread's reference is set before it first runs (fork, clone, spawn)
//! and replaced only by its own exec commit, so the thread reads it without a
//! lock (`current`). Faults, mmap, munmap, mprotect, brk, madvise, mlock and
//! the fork copy reach the space through it, without PROCESS_MANAGER.
//!
//! What each lock covers:
//! * the mapping lock (`Mapping`): the VMAs, the program break, mmap
//!   placement, the image sizes and the framebuffer mapping;
//! * the page-table lock (`Tables`): the table, the user stack bounds and the
//!   memory-lock records, which a stack-growth fault changes while it holds
//!   the mapping lock only shared.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

pub use super::address_space_core::{
    install_absent, FaultEnv, FaultMode, FaultSteps, Installed, Lookup, NoTarget, PageInstall, Resolution,
    FAULT_LOCK_TRIES, FAULT_MEMORY_WAITS,
};
use super::process_memory::ProcessPageTable;
use crate::task::scheduler::pressure::{Delay, Stall};
use super::vma::Vma;
use super::vma_index::VmaIndex;

/// The mapping metadata under the mapping lock.
#[derive(Debug, Clone, Copy)]
pub struct Segment {
    pub start: u64,
    pub bytes: u64,
    pub flags: u32,
    pub offset: u64,
}

/// Whether the calling process runs under READ_IMPLIES_EXEC (personality(2)).
/// It belongs to the process, not to the memory, which a CLONE_VM child shares.
pub fn read_implies_exec() -> bool {
    crate::task::thread::current_thread_signals()
        .is_some_and(|signals| signals.read_implies_exec.load(Ordering::Relaxed))
}

pub struct Mapping {
    pub segments: Option<Arc<Vec<Segment>>>,
    /// Disjoint virtual memory areas, iterated in descending start-address order.
    pub vmas: VmaIndex,
    /// Heap start address (page-aligned, set from the ELF segments' end).
    pub heap_start: u64,
    /// Current heap end (program break).
    pub heap_end: u64,
    /// The page whose code ends a signal handler that names no return, or 0
    /// until one asks (`syscall::signal::signal_return`).
    #[cfg(target_arch = "aarch64")]
    pub signal_return: u64,
    /// Next hint address for mmap allocation (grows downward).
    pub mmap_hint: u64,
    /// Ranges mmap placement handed out whose VMAs are not published yet
    /// (`memory_common::place_below_hint`).
    pub mmap_pending: Vec<(u64, u64)>,
    /// Free space in the mmap window derived from `vmas` and `mmap_pending`.
    pub(crate) mmap_gaps: Option<crate::syscall::memory_common::MmapGaps>,
    /// personality(2): the image started under ADDR_COMPAT_LAYOUT.
    pub bottom_up: bool,
    pub image_size: u64,
    /// The most bytes mapped at once, and the stack's as of now. A stack that
    /// grows holds this mapping shared, so both are atomic.
    peak_bytes: AtomicU64,
    stack_bytes: AtomicU64,
    pub image_data_size: u64,
    /// Framebuffer mmap info, if the space has an mmap'd framebuffer.
    pub fb_mmap: Option<crate::process::process::FbMmapInfo>,
    /// The contexts of io_setup(2), which end with the space.
    pub asynchronous: Vec<Arc<crate::syscall::aio::Context>>,
    /// The resource limits of the process this space was made for, which the
    /// space's GPU reservations are charged to. A change is held to the
    /// caller's (`caller_limits`).
    pub limits: Arc<crate::process::limits::Limits>,
    /// The space's identity (`AddressSpaceCore::id`), 0 while it is being built.
    space: u64,
    /// The thread group whose window memory counts against the space's limit.
    pub group: u64,
}

impl Mapping {
    pub fn new(limits: Arc<crate::process::limits::Limits>, group: u64) -> Self {
        Self {
            vmas: VmaIndex::new(),
            heap_start: 0,
            heap_end: 0,
            #[cfg(target_arch = "aarch64")]
            signal_return: 0,
            mmap_hint: crate::memory::vma::MMAP_REGION_END,
            mmap_pending: Vec::new(),
            mmap_gaps: None,
            segments: None,
            bottom_up: false,
            image_size: 0,
            peak_bytes: AtomicU64::new(0),
            stack_bytes: AtomicU64::new(0),
            image_data_size: 0,
            fb_mmap: None,
            asynchronous: Vec::new(),
            limits,
            space: 0,
            group,
        }
    }

    /// An exec's or a spawn's new image: its mmap window is empty but for `vmas`, and is
    /// filled in the direction `persona` asks for (personality(2)).
    pub fn start_image(&mut self, vmas: VmaIndex, persona: u32) {
        self.mmap_hint = crate::memory::vma::MMAP_REGION_END;
        self.vmas = vmas;
        self.mmap_gaps = None;
        self.bottom_up = persona & crate::process::persona::ADDR_COMPAT_LAYOUT != 0;
    }

    /// The limits that hold for a change of this space, whose lock is held:
    /// those of the calling thread's process when it runs on the space, since
    /// a vfork child has limits of its own on its parent's memory. Another
    /// caller changes it for the process it was made for.
    pub fn caller_limits(&self) -> &crate::process::limits::Limits {
        #[cfg(target_arch = "x86_64")]
        let thread = crate::per_cpu::current_thread();
        #[cfg(target_arch = "aarch64")]
        let thread = crate::per_cpu_aarch64::current_thread();
        thread
            .filter(|thread| thread.address_space.as_ref().is_some_and(|space| space.id() == self.space))
            .and_then(|thread| thread.resource_limits.as_deref())
            .unwrap_or(&self.limits)
    }

    pub(crate) fn vma_at(&self, address: u64) -> Option<&Vma> {
        self.vmas.find(address)
    }

    pub(crate) fn overlapping_vma(&self, start: u64, end: u64) -> Option<&Vma> {
        self.vmas.overlapping(start, end).next()
    }

    /// Publish a VMA after taking any pending placement out of the list.
    pub(crate) fn push_vma(&mut self, vma: Vma) {
        crate::syscall::memory_common::MmapGaps::cover(
            &mut self.mmap_gaps,
            vma.start.as_u64(),
            vma.end.as_u64(),
        );
        self.vmas.insert(vma);
        self.note_size();
    }

    pub(crate) fn note_size(&self) {
        let size = self.image_size
            .saturating_add(self.heap_bytes())
            .saturating_add(self.stack_bytes.load(Ordering::Relaxed))
            .saturating_add(self.vmas.bytes());
        self.peak_bytes.fetch_max(size, Ordering::Relaxed);
    }

    /// The stack is new, or has grown. Page-table lock held.
    pub(crate) fn note_stack(&self, tables: &Tables) {
        self.stack_bytes.store(tables.stack_bytes(), Ordering::Relaxed);
        self.note_size();
    }

    pub(crate) fn heap_bytes(&self) -> u64 {
        self.heap_end.saturating_sub(self.heap_start)
    }

    /// The program's text: the pages of its executable segments, as VmExe of
    /// proc_pid_status(5).
    pub(crate) fn code_bytes(&self) -> u64 {
        let segments = self.segments.as_ref().map_or(&[][..], |segments| segments.as_slice());
        let text = segments.iter().filter(|segment| segment.flags & 1 != 0);
        crate::fs::procfs::status_memory::covered(text.map(|segment| (segment.start, segment.start + segment.bytes)))
    }
}

/// The page tables and what a fault changes with them, under the page-table
/// lock.
pub struct Tables {
    pub table: Option<Box<ProcessPageTable>>,
    /// Bottom of the user stack (lowest mapped address; grows down on demand).
    pub stack_bottom: u64,
    /// Top of the user stack, fixed when it is allocated.
    pub stack_top: u64,
    pub memory_locks: super::locked::MemoryLocks,
    /// The last of `swapd`'s rounds that came by. The rows of one process's
    /// threads share the space.
    pub swap_round: u64,
    /// The process is being ended for its memory (`memory::oom`).
    pub oom_chosen: bool,
}

impl Tables {
    pub fn new(table: Option<Box<ProcessPageTable>>) -> Self {
        Self { table, stack_bottom: 0, stack_top: 0, memory_locks: Default::default(), swap_round: 0, oom_chosen: false }
    }

    pub fn stack_bytes(&self) -> u64 {
        self.stack_top.saturating_sub(self.stack_bottom)
    }
}

pub type AddressSpace = super::address_space_core::AddressSpaceCore<Mapping, Tables, crate::sync::KernelCpu>;
pub type MappingRead<'a> = super::address_space_core::MappingRead<'a, Mapping, crate::sync::KernelCpu>;
pub type MappingWrite<'a> = super::address_space_core::MappingWrite<'a, Mapping, crate::sync::KernelCpu>;
pub type TablesGuard<'a> = crate::sync::SpinLockGuard<'a, Tables>;

/// A new address space for `tables`, identified by its table's
/// `address_space` (not reused), or a fresh identity when it has no table,
/// with its root recorded.
fn new_space(mut mapping: Mapping, tables: Tables) -> AddressSpace {
    mapping.note_stack(&tables);
    static NEXT_EMPTY_ID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1 << 63);
    let id = tables.table.as_ref().map(|t| t.address_space()).unwrap_or_else(|| {
        NEXT_EMPTY_ID.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
    });
    mapping.space = id;
    let root = tables.table.as_ref().map_or(0, |t| t.level_4_frame().start_address().as_u64());
    let space = AddressSpace::new(id, mapping, tables);
    space.set_root(root);
    space
}

/// An address space being built for a process no thread runs yet (spawn,
/// exec, a fork's child): its metadata and tables, owned outright, so no lock
/// is taken. Dropped unfinished, it releases its table as an unpublished one
/// (`UnpublishedPageTable`), the never-installed path (issue 588).
pub struct Building {
    pub mapping: Mapping,
    pub tables: Tables,
    pid: u64,
}

impl Building {
    pub fn new(mapping: Mapping, table: Option<Box<ProcessPageTable>>, pid: u64) -> Self {
        Self { mapping, tables: Tables::new(table), pid }
    }

    pub fn mapped_bytes(&self) -> u64 {
        crate::process::limits::mapped_bytes(&self.mapping, &self.tables)
    }

    /// The address space, with one row. The allocation comes first, so a
    /// refusal (E1's out-of-memory rule) leaves the table to this builder's
    /// release.
    pub fn finish(self) -> Result<Arc<AddressSpace>, &'static str> {
        Ok(self.finish_into(reserve()?))
    }

    /// `finish` into an allocation `reserve` made earlier, for a commit that
    /// may not fail (exec's).
    pub fn finish_into(mut self, mut slot: SpaceSlot) -> Arc<AddressSpace> {
        let limits = self.mapping.limits.clone();
        let mapping = core::mem::replace(&mut self.mapping, Mapping::new(limits, 0));
        let tables = core::mem::replace(&mut self.tables, Tables::new(None));
        Arc::get_mut(&mut slot)
            .expect("a new allocation has one owner")
            .write(new_space(mapping, tables));
        // SAFETY: written just above.
        unsafe { slot.assume_init() }
    }
}

impl AddressSpace {
    /// The last row left this space (exit or exec, under PROCESS_MANAGER):
    /// take its table out for retirement, with its VMAs moved into the table
    /// (`ProcessPageTable::retain_file_vmas`), so the file bindings keep their
    /// custody until the root retires and the System V attachments end now,
    /// as before E2.8. The memory-lock records and the gap index go.
    ///
    /// The mapping lock is taken with a spinning try, not a sleeping
    /// acquisition, because PROCESS_MANAGER is held. That ends: no thread
    /// runs on the space any more, and each other holder (a /proc reader, a
    /// revocation, a GPU reservation) holds it briefly, at a raised depth, and
    /// takes no PROCESS_MANAGER while it does. The try's guard releases with
    /// a deferred wake, so a parked contender (a /proc reader, a shm
    /// invalidation) is not woken through the scheduler lock under
    /// PROCESS_MANAGER.
    pub fn retire_tables(&self) -> Option<Box<ProcessPageTable>> {
        let mut mapping = loop {
            if let Some(mapping) = self.try_write() {
                break mapping;
            }
            core::hint::spin_loop();
        };
        let mut tables = self.tables();
        mapping.mmap_gaps = None;
        mapping.asynchronous.iter().for_each(|context| context.left());
        tables.memory_locks.clear();
        let Some(mut table) = tables.table.take() else {
            mapping.vmas.clear();
            return None;
        };
        table.retain_file_vmas(&mut mapping.vmas);
        #[cfg(target_arch = "x86_64")]
        table.note_space_shared(self.ever_shared());
        Some(table)
    }
}

/// An allocation for an address space, taken before a commit that may not fail.
pub type SpaceSlot = Arc<core::mem::MaybeUninit<AddressSpace>>;

/// Allocate room for an address space (`Building::finish_into`).
pub fn reserve() -> Result<SpaceSlot, &'static str> {
    Arc::<AddressSpace>::try_new_uninit().map_err(|_| "address space allocation failed")
}

impl Drop for Building {
    fn drop(&mut self) {
        if let Some(table) = self.tables.table.take() {
            drop(crate::memory::process_memory::UnpublishedPageTable::from_box(table, self.pid));
        }
    }
}

/// The address space the current thread runs on, read from the thread
/// without a lock: only the thread's own exec replaces it.
pub fn current() -> Option<Arc<AddressSpace>> {
    #[cfg(target_arch = "x86_64")]
    let thread = crate::per_cpu::current_thread();
    #[cfg(target_arch = "aarch64")]
    let thread = crate::per_cpu_aarch64::current_thread();
    thread.and_then(|thread| thread.address_space.clone())
}

/// The address space the current thread runs on, borrowed for the length of
/// a fault: the thread cannot exec while it is inside its own fault, so the
/// reference outlives the borrow without a count.
pub fn current_for_fault() -> Option<&'static AddressSpace> {
    #[cfg(target_arch = "x86_64")]
    let thread = crate::per_cpu::current_thread();
    #[cfg(target_arch = "aarch64")]
    let thread = crate::per_cpu_aarch64::current_thread();
    thread.and_then(|thread| thread.address_space.as_deref())
}

/// The address space process `pid` runs on, found under PROCESS_MANAGER and
/// returned after it is released, so the caller may take its locks.
pub fn space_of(pid: u64) -> Option<Arc<AddressSpace>> {
    crate::process::with_process_manager(|manager| {
        manager
            .get_process(crate::process::ProcessId::new(pid))
            .and_then(|process| process.address_space.clone())
    })
    .flatten()
}

/// RLIMIT_AS room the space has left, with `bytes` more mapped: whether
/// they fit. Mapping lock shared and the page-table lock, briefly.
pub fn fits_address_limit(space: &AddressSpace, bytes: u64) -> bool {
    let mapping = space.read();
    let tables = space.tables();
    crate::process::limits::mapped_bytes(&mapping, &tables).saturating_add(bytes)
        <= mapping.caller_limits().get(crate::process::limits::AS).soft
}

/// Reserve `bytes` of GPU backing against the space's RLIMIT_AS, under the
/// mapping lock that mmap and brk hold. Returns the limits the reservation is
/// charged to, or no limits when it does not fit.
pub fn reserve_gpu_bytes(space: &AddressSpace, bytes: u64) -> Option<Arc<crate::process::limits::Limits>> {
    let mapping = space.write();
    let tables = space.tables();
    crate::process::limits::reserve_gpu_bytes(&mapping, &tables, bytes).then(|| mapping.limits.clone())
}

/// What /proc reports of an address space, read under its mapping lock
/// shared and its page-table lock, with no PROCESS_MANAGER held (E2.8).
#[derive(Clone, Copy, Default)]
pub struct MemorySnapshot {
    /// Bytes RLIMIT_AS counts (`limits::mapped_bytes`).
    pub mapped: u64,
    pub code: u64,
    pub heap: u64,
    pub stack: u64,
    /// The image, heap, stack and VMA bytes, as /proc/[pid]/stat's vsize.
    pub virtual_size: u64,
    /// User pages present in the table.
    pub resident_pages: u64,
    pub peak_pages: u64,
    pub peak_bytes: u64,
    pub table_frames: usize,
    pub locked: u64,
    /// Pages copy-on-write faults copied into the space (`ProcessPageTable::cow_copies`).
    pub cow_copies: u64,
    /// Pages in swap.
    pub swapped_pages: u64,
}

impl MemorySnapshot {
    pub fn of(space: &AddressSpace) -> Self {
        let mapping = space.read();
        let tables = space.tables();
        let (heap, stack) = (mapping.heap_bytes(), tables.stack_bytes());
        let virtual_size = mapping.image_size
            .saturating_add(heap + stack)
            .saturating_add(mapping.vmas.bytes());
        let resident = tables
            .table
            .as_ref()
            .map(|table| table.resident)
            .unwrap_or_default();
        Self {
            mapped: crate::process::limits::mapped_bytes(&mapping, &tables),
            code: mapping.code_bytes(),
            heap,
            stack,
            virtual_size,
            resident_pages: resident.pages,
            peak_pages: resident.peak,
            peak_bytes: mapping.peak_bytes.load(Ordering::Relaxed).max(virtual_size),
            table_frames: tables.table.as_ref().map_or(0, |table| table.table_frames()),
            locked: tables.memory_locks.bytes(),
            cow_copies: tables.table.as_ref().map_or(0, |table| table.cow_copies()),
            swapped_pages: tables.table.as_ref().map_or(0, |table| table.swapped.pages()),
        }
    }

    /// The snapshot of process `pid`'s address space, or an empty one.
    pub fn of_process(pid: u64) -> Self {
        space_of(pid).map_or(Self::default(), |space| Self::of(&space))
    }
}

/// The kernel's side of `resolve_fault` (E2.9, docs/plans/e2-sleepable-contexts.md
/// §5.2): a fault parks through `task::park` on the progress sequence it
/// read. A fault that finds no frame waits for a pass of `swapd` when there is
/// room in swap, and otherwise for `memory::oom` to end a process.
///
/// A fault in user mode has no system call's section, and a kill takes a thread
/// that sleeps outside of one without unwinding its stack. So each sleep here
/// opens one (`KillCustody::ensure`): the kill stays pending, and the fault ends
/// `Killed`.
pub struct KernelFaultEnv;

static FAULT_RESTARTS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static FAULT_RESTARTS_MOST: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

impl FaultEnv for KernelFaultEnv {
    #[track_caller]
    fn park<W: AsRef<crate::sync::Progress>>(&self, target: W, seen: u64) -> crate::sync::ProgressEnd {
        let Some(_custody) = crate::task::thread::KillCustody::ensure() else {
            return crate::sync::ProgressEnd::Killed;
        };
        let end = target.as_ref().wait_past(seen);
        drop(target);
        end
    }

    #[track_caller]
    fn park_for_memory(&self, target: &crate::sync::Progress, seen: u64) -> crate::sync::ProgressEnd {
        let _stall = Stall::new(Delay::Reclaim);
        self.park(target, seen)
    }

    fn reclaim(&self) -> Option<(&crate::sync::Progress, u64)> {
        super::swap::ask(1, super::swap::ANY_ZONE)
    }

    fn endings(&self) -> u64 {
        super::oom::endings()
    }

    fn nobody_left(&self) -> u64 {
        super::oom::nobody_left()
    }

    fn end_a_process(&self, insist: Option<(u64, u32)>) -> Option<(&crate::sync::Progress, u64)> {
        // No process has what the testing build only pretends is short.
        if super::frame_allocator::simulated_oom() {
            return None;
        }
        // The fault has given back what it got. What comes free from here on is news.
        let free = super::frame_allocator::free_frames();
        super::oom::end_a_process(
            insist.map(|(endings, insisted)| super::oom_score::Tried { endings, free, most: free, insisted }),
        )
    }

    fn pause(&self) {
        // A thread that a kill has claimed goes on to look for that.
        let Some(_custody) = crate::task::thread::KillCustody::ensure() else { return };
        crate::task::park::retry_pause();
    }

    fn is_vital(&self) -> bool {
        super::oom::is_first(current_pid())
    }

    fn restarted(&self, restarts: u32) {
        FAULT_RESTARTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        FAULT_RESTARTS_MOST.fetch_max(restarts as u64, core::sync::atomic::Ordering::Relaxed);
    }

    fn kill_pending(&self) -> bool {
        crate::task::park::kill_pending()
    }
}

/// Faults restarted after a wait, and the most restarts one fault took: a
/// livelock shows here by count (`/proc/breenix/kmem`).
pub fn fault_restarts() -> (u64, u64) {
    (
        FAULT_RESTARTS.load(core::sync::atomic::Ordering::Relaxed),
        FAULT_RESTARTS_MOST.load(core::sync::atomic::Ordering::Relaxed),
    )
}

/// Whether a fault may park (`FaultMode`): the interrupted context had
/// interrupts enabled (`irqs_enabled`), the access is not a nofault copy,
/// and the context may park once the handler restores those interrupts
/// (`task::park::fault_may_park`).
pub fn fault_mode(irqs_enabled: bool) -> FaultMode {
    if irqs_enabled && !crate::syscall::userptr::uaccess_nofault() && crate::task::park::fault_may_park() {
        FaultMode::Sleepable
    } else {
        FaultMode::Atomic
    }
}

/// The PID of the current thread's process (0 for a kernel thread), for the
/// teardown and fault tracing that names a process.
pub fn current_pid() -> u64 {
    #[cfg(target_arch = "x86_64")]
    let thread = crate::per_cpu::current_thread();
    #[cfg(target_arch = "aarch64")]
    let thread = crate::per_cpu_aarch64::current_thread();
    thread.and_then(|thread| thread.owner_pid).unwrap_or(0)
}

/// Whether the current thread has CAP_IPC_LOCK, read from
/// the identity its row published to the thread (`Process::publish_identity`)
/// without PROCESS_MANAGER. The RLIMIT_MEMLOCK exemption.
pub fn current_privileged() -> bool {
    #[cfg(target_arch = "x86_64")]
    let thread = crate::per_cpu::current_thread();
    #[cfg(target_arch = "aarch64")]
    let thread = crate::per_cpu_aarch64::current_thread();
    thread
        .and_then(|thread| thread.signals.mirror.identity())
        .is_some_and(|identity| identity.has(crate::process::capability::IPC_LOCK))
}

/// An address space held for a mapping change: the page-table lock and the
/// mapping lock exclusive, taken in that order's reverse (mapping, then
/// tables) and released tables first. The fields' names follow the process
/// row fields they replace. No section holding one sleeps or touches user
/// memory through the hardware: a fault there would refault forever.
pub struct SpaceMut<'a> {
    pub tables: TablesGuard<'a>,
    pub mapping: MappingWrite<'a>,
    /// The RLIMIT_MEMLOCK exemption of the process making the change.
    pub privileged: bool,
}

impl SpaceMut<'_> {
    pub fn mapped_bytes(&self) -> u64 {
        crate::process::limits::mapped_bytes(&self.mapping, &self.tables)
    }

    pub fn data_bytes(&self) -> u64 {
        crate::process::limits::data_bytes(&self.mapping)
    }

    pub(crate) fn push_vma(&mut self, vma: Vma) {
        self.mapping.push_vma(vma);
    }
}

impl AddressSpace {
    /// Take the mapping lock exclusive (may park), then the page-table lock.
    /// PROCESS_MANAGER must not be held.
    #[track_caller]
    pub fn change(&self, privileged: bool) -> SpaceMut<'_> {
        let mapping = self.write();
        let tables = self.tables();
        SpaceMut { tables, mapping, privileged }
    }

    /// `change` for the current thread's own mapping syscall.
    #[track_caller]
    pub fn change_current(&self) -> SpaceMut<'_> {
        self.change(current_privileged())
    }
}
