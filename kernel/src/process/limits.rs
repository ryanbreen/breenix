//! Per-process Linux resource limits. All updates are serialized by PROCESS_MANAGER.
use super::{Process, ProcessId, ProcessManager};
use crate::memory::address_space::{Mapping, Tables};
use crate::memory::address_space_core::{Lookup, NoTarget};
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub const CPU: usize = 0;
pub const FSIZE: usize = 1;
pub const DATA: usize = 2;
pub const STACK: usize = 3;
pub const CORE: usize = 4;
pub const NPROC: usize = 6;
pub const NOFILE: usize = 7;
pub const MEMLOCK: usize = 8;
pub const AS: usize = 9;
pub const SIGPENDING: usize = 11;
pub const MSGQUEUE: usize = 12;
pub const NICE: usize = 13;
pub const RTPRIO: usize = 14;
pub const COUNT: usize = 16;
pub const INFINITY: u64 = u64::MAX;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Rlimit {
    pub soft: u64,
    pub hard: u64,
}

fn defaults() -> [Rlimit; COUNT] {
    let mut limits = [Rlimit {
        soft: INFINITY,
        hard: INFINITY,
    }; COUNT];
    limits[STACK].soft = crate::memory::layout::DEFAULT_USER_STACK_LIMIT;
    limits[NOFILE] = Rlimit {
        soft: crate::ipc::fd::DEFAULT_LIMIT as u64,
        hard: crate::ipc::MAX_FDS as u64,
    };
    limits[CORE].soft = 0;
    // No real-time priority and no lower nice value without privilege, as on Linux.
    limits[RTPRIO] = Rlimit { soft: 0, hard: 0 };
    limits[NICE] = Rlimit { soft: 0, hard: 0 };
    limits[SIGPENDING] = Rlimit {
        soft: DEFAULT_SIGPENDING,
        hard: DEFAULT_SIGPENDING,
    };
    // The bytes one real user's POSIX message queues may hold, charged when
    // each is created (`ipc::mqueue::store::MessageStore::footprint`).
    limits[MSGQUEUE] = Rlimit {
        soft: crate::ipc::mqueue::store::DEFAULT_MSGQUEUE_BYTES,
        hard: crate::ipc::mqueue::store::DEFAULT_MSGQUEUE_BYTES,
    };
    limits
}

/// RLIMIT_SIGPENDING's default: how many realtime signal instances one real
/// user may have queued, which bounds the kernel memory they hold.
const DEFAULT_SIGPENDING: u64 = 4096;

/// The calling process's own soft limit of `which`.
pub(crate) fn callers(which: usize) -> u64 {
    let tid = crate::task::scheduler::current_thread_id();
    let guard = super::manager();
    let row = tid.and_then(|tid| guard.as_ref()?.find_process_by_thread(tid));
    row.map_or(INFINITY, |(_, process)| process.limits.get(which).soft)
}

/// Count the user's unreaped tasks under the same lock that publishes a fork.
/// Zombies retain their charge until wait reaps them; the iterator excludes tombstones.
/// A user's tasks are counted in each user namespace for itself. All that is in one counts
/// above for the user who made it too, whose limit then holds there.
pub fn fork_allowed(manager: &ProcessManager, pid: ProcessId) -> bool {
if crate::test_control::take(breengel_abi::tc_point::LAUNCH_FORK_FAIL, pid.as_u64()).is_some() {
    return false;
}
let Some(parent) = manager.get_process(pid) else {
    return false;
};
if parent.cred.uid == crate::fs::attrs::Kuid::ROOT || parent.cred.past_user_limits() {
    return true;
}
let mut limit = parent.limits.get(NPROC).soft;
super::ns_limits::chain(&parent.cred.user_ns, parent.cred.uid).all(|user| {
    // What is in the first user namespace, as almost all is, counts there alone.
    let counts = |p: &Process| match p.cred.user_ns.is_first() {
        true => p.cred.uid == user.1 && user.0.is_first(),
        false => super::ns_limits::chain(&p.cred.user_ns, p.cred.uid).any(|one| one == user),
    };
    let count = manager.iter_processes().filter(|(_, p)| counts(p)).count() as u64;
    count < core::mem::replace(&mut limit, user.0.makers_processes())
})
}

/// Grow the user stack down to the page holding `addr`. Growth respects
/// the soft stack and address-space limits, the stack reservation, and live
/// VMAs. The bottom moves with each page, so partial growth leaves it at the
/// lowest page mapped. Stack pages are non-executable. An address at or above
/// the bottom needs no growth; another thread may have grown the stack past
/// it first. `Resolved` when `addr`'s page is mapped now.
///
/// The mapping lock is held (shared is enough) and the page-table lock, which
/// covers the stack bounds and the memory-lock records. `privileged` is the
/// RLIMIT_MEMLOCK exemption when the caller knows the process's credentials:
/// a fault reads no process row and passes false.
pub fn grow_user_stack(
mapping: &Mapping,
tables: &mut Tables,
addr: u64,
privileged: bool,
) -> Lookup<NoTarget> {
    #[cfg(target_arch = "aarch64")]
    use crate::memory::arch_stub::{Page, PageTableFlags, Size4KiB, VirtAddr};
    use crate::memory::frame_allocator::{allocate_frame, deallocate_leaf_frame};
    use crate::memory::stack_growth::permits_stack_growth;
    #[cfg(target_arch = "x86_64")]
    use x86_64::{
        structures::paging::{Page, PageTableFlags, Size4KiB},
        VirtAddr,
    };

    let limits = mapping.caller_limits();
    let stack_top = tables.stack_top;
    let stack_bottom = tables.stack_bottom;
    let page_aligned = addr & !0xFFF;
    if !permits_stack_growth(
        stack_bottom..stack_top,
        page_aligned,
        limits.get(STACK).soft,
        limits.get(AS).soft,
        || mapped_bytes(mapping, tables),
        mapping.vmas.iter().map(|v| v.start.as_u64()..v.end.as_u64()),
    ) {
        return Lookup::Unhandled;
    }
    if page_aligned < stack_bottom
        && tables.memory_locks.future
        && (crate::syscall::memory_advice::check_limit(
            privileged,
            limits,
            &tables.memory_locks,
            tables.memory_locks.additional(page_aligned, stack_bottom),
        )
        .is_err()
            || !tables.memory_locks.can_insert(page_aligned, stack_bottom))
    {
        return Lookup::Unhandled;
    }
    let Some(page_table) = tables.table.as_mut() else {
        return Lookup::Unhandled;
    };
    if addr >= stack_bottom {
        let mapped = page_table.translate(VirtAddr::new(page_aligned)).is_some();
        return if mapped { Lookup::Resolved } else { Lookup::Unhandled };
    }

    #[cfg(target_arch = "aarch64")]
    let hhdm_base = crate::arch_impl::aarch64::constants::HHDM_BASE;
    #[cfg(target_arch = "x86_64")]
    let hhdm_base = crate::memory::physical_memory_offset().as_u64();
    let flags = PageTableFlags::PRESENT
        | PageTableFlags::WRITABLE
        | PageTableFlags::USER_ACCESSIBLE
        | PageTableFlags::NO_EXECUTE;
    let mut page_addr = stack_bottom;
    let mut grown = Lookup::Resolved;
    while page_addr > page_aligned {
        page_addr -= 4096;
        let Some(frame) = allocate_frame() else {
            grown = Lookup::NoMemory;
            break;
        };
        // SAFETY: the frame was just allocated and is reached through the
        // direct map; no other mapping refers to it yet.
        unsafe {
            core::ptr::write_bytes(
                (hhdm_base + frame.start_address().as_u64()) as *mut u8,
                0,
                4096,
            );
        }
        let page: Page<Size4KiB> = Page::containing_address(VirtAddr::new(page_addr));
        if page_table.map_page(page, frame, flags).is_err() {
            // The page was not mapped, so a table for it was what was missing.
            let _ = deallocate_leaf_frame(frame);
            grown = Lookup::NoMemory;
            break;
        }
        // The page was not present, and x86 caches no translation for a
        // non-present page, so no other CPU has one to drop.
        #[cfg(target_arch = "x86_64")]
        x86_64::instructions::tlb::flush(VirtAddr::new(page_addr));
        tables.stack_bottom = page_addr;
    }

    // ARM64: make the new descriptors visible to the table walker before
    // the access is made. They replace invalid entries, which the TLB
    // does not hold, so no invalidation is needed.
    // SAFETY: barriers only.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb ishst", "isb", options(nostack, preserves_flags));
    }
    mapping.note_stack(tables);
    let bottom = tables.stack_bottom;
    crate::syscall::memory_advice::record_future(tables, bottom, stack_bottom);
    grown
}

/// The bytes the address space maps, for RLIMIT_AS: the image, the heap, the
/// stack, the VMAs, the window memory its thread group is charged and its GPU
/// reservations. Mapping lock and page-table lock held.
pub fn mapped_bytes(mapping: &Mapping, tables: &Tables) -> u64 {
    let bytes = mapping.image_size
        .saturating_add(mapping.heap_bytes())
        .saturating_add(tables.stack_bytes())
        .saturating_add(mapping.vmas.bytes());
    // Window remnants this process holds as an evidence holder, and window memory it
    // owns but has unmapped (docs/gui/breengel.md sections 17.2 and 17.3), count
    // against its address-space limit too.
    let bytes = bytes.saturating_add(crate::window::charged_bytes(mapping.group, &mapping.vmas));
    bytes.saturating_add(mapping.limits.gpu_bytes.load(Ordering::Acquire))
}

/// Reserve GPU backing against RLIMIT_AS under the mapping lock that mmap,
/// brk and stack growth also hold.
pub fn reserve_gpu_bytes(mapping: &Mapping, tables: &Tables, bytes: u64) -> bool {
    if mapped_bytes(mapping, tables).saturating_add(bytes) > mapping.caller_limits().get(AS).soft {
        return false;
    }
    mapping.limits.gpu_bytes.fetch_add(bytes, Ordering::AcqRel);
    true
}

/// The bytes RLIMIT_DATA counts. Mapping lock held.
pub fn data_bytes(mapping: &Mapping) -> u64 {
    mapping.image_data_size
        .saturating_add(mapping.heap_end.saturating_sub(mapping.heap_start))
        .saturating_add(mapping.vmas.data_bytes())
}

impl Process {
    /// Consume scheduler-produced CPU signals without taking its lock.
    pub fn check_cpu_limit(&mut self) {
        if self.limits.pending.load(Ordering::Acquire) == 0 {
            return;
        }
        let pending = self.limits.pending.fetch_and(!1, Ordering::AcqRel);
        if pending & 1 != 0 {
            self.signals.set_pending(crate::signal::constants::SIGXCPU);
        }
        if pending & 2 != 0 {
            self.signals.set_pending(crate::signal::constants::SIGKILL);
        }
    }
}

/// Shared by CLONE_VM siblings, independently copied by fork and spawn.
/// PM serializes limit reads and updates; the scheduler reads CPU thresholds
/// atomically and charges time without acquiring PM or walking thread rows.
pub struct Limits {
    values: [(AtomicU64, AtomicU64); COUNT],
    ticks: AtomicU64,
    next: AtomicU64,
    pending: AtomicU32,
    gpu_bytes: AtomicU64,
}

impl Limits {
    pub fn release_gpu_bytes(&self, bytes: u64) {
        self.gpu_bytes.fetch_sub(bytes, Ordering::AcqRel);
    }

    pub fn has_pending_cpu_signals(&self) -> bool {
        self.pending.load(Ordering::Acquire) != 0
    }

    /// The default limits, refused before the process holding them is
    /// published when they cannot be allocated (E1-13).
    pub fn try_new() -> Result<Arc<Self>, alloc::alloc::AllocError> {
        Self::try_from_values(defaults())
    }

    fn try_from_values(values: [Rlimit; COUNT]) -> Result<Arc<Self>, alloc::alloc::AllocError> {
        Arc::try_new(Self {
            values: values.map(|v| (AtomicU64::new(v.soft), AtomicU64::new(v.hard))),
            ticks: AtomicU64::new(0),
            next: AtomicU64::new(0),
            pending: AtomicU32::new(0),
            gpu_bytes: AtomicU64::new(0),
        })
    }

    /// A child's copy of these limits (fork, spawn), refused as `try_new` is.
    pub fn try_inherit(&self) -> Result<Arc<Self>, alloc::alloc::AllocError> {
        Self::try_from_values(core::array::from_fn(|i| self.get(i)))
    }

    pub fn get(&self, resource: usize) -> Rlimit {
        Rlimit {
            soft: self.values[resource].0.load(Ordering::Acquire),
            hard: self.values[resource].1.load(Ordering::Acquire),
        }
    }

    pub fn set(&self, resource: usize, value: Rlimit) {
        self.values[resource].1.store(value.hard, Ordering::Release);
        self.values[resource].0.store(value.soft, Ordering::Release);
        if resource == CPU {
            self.next.store(0, Ordering::Release);
            self.charge_cpu(0);
        }
    }

    /// Charge one execution interval. Exited threads' time remains in the group.
    pub fn charge_cpu(&self, ticks: u64) {
        let total = self
            .ticks
            .fetch_add(ticks, Ordering::Relaxed)
            .saturating_add(ticks);
        let limit = self.get(CPU);
        if limit.soft == INFINITY && limit.hard == INFINITY {
            return;
        }
        let seconds = total.saturating_mul(crate::time::timer::MS_PER_TICK) / 1000;
        if seconds >= limit.hard.max(1) {
            self.pending.fetch_or(2, Ordering::Release);
        } else if seconds >= limit.soft.max(1) {
            let next = self.next.load(Ordering::Relaxed);
            if seconds >= next
                && self
                    .next
                    .compare_exchange(
                        next,
                        seconds.saturating_add(1),
                        Ordering::AcqRel,
                        Ordering::Relaxed,
                    )
                    .is_ok()
            {
                self.pending.fetch_or(1, Ordering::Release);
            }
        }
    }
}
