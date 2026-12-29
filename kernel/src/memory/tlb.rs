//! Translation Lookaside Buffer (TLB) management
//!
//! The TLB caches virtual-to-physical address translations, and must be
//! flushed when page table entries are modified to ensure the CPU sees
//! the updated mappings.
//!
//! ## x86_64: shootdown
//!
//! `invlpg` and a CR3 reload act on the executing CPU only. Every flush that
//! follows a page-table change (`flush_page`, `flush_all`) therefore also asks
//! every other online CPU to make the same invalidation, and waits until each
//! one has acknowledged before returning, so a caller that frees a frame after
//! the flush knows no CPU can still reach it through a stale translation.
//!
//! Without PCIDs a CR3 write drops every non-global translation, so a CPU can
//! hold translations only for the root it has loaded since its last CR3 write,
//! which kernel threads keep using after a user thread leaves. Every CR3 load
//! is announced first: Rust writes call `note_root_load`, `set_next_cr3` does
//! it for the root the interrupt-return stubs load, and the stubs' other load
//! restores `saved_process_cr3`, the root the CPU entered the kernel on. The
//! syscall-return signal path reloads the running process's own root, already
//! announced by whichever of these put this CPU on it.
//!
//! A flush of one user address space (`flush_user_page`, `flush_user_pages`) therefore goes only to
//! the CPUs whose announced root, `next_cr3` or `saved_process_cr3` names that
//! space; an unmap by a process running alone costs no NMI. A flush that names
//! no address space (`flush_page`, `flush_all`: kernel mappings, or callers
//! that do not say whose table they changed) asks every other online CPU. The
//! receiver skips work that cannot apply to it: an address-space release is a
//! no-op on a CPU that does not have that root loaded, so it is sent only to
//! CPUs not known to be on the master kernel PML4.
//!
//! An idle CPU leaves the user root it was lazily running on for the master
//! kernel PML4 (`load_kernel_root`) before it halts, so no flush of a user
//! address space, and no release of one, waits for a CPU that is halted. A
//! halted vCPU answers only once its host runs it again, and under nested
//! virtualization that took up to 265 ms. The kernel root is announced after
//! the CR3 write, not before, so a CPU is skipped only once it no longer has
//! the user root loaded.
//!
//! Requests are delivered as NMIs. The kernel spins on many locks with
//! interrupts masked; a fixed-vector IPI to a CPU spinning on a lock the
//! initiator holds would never be taken, and the initiator would wait forever.
//! An NMI is taken whatever RFLAGS.IF says. The handler uses no lock, no GS
//! base and no allocation: it finds its CPU from its local APIC id.
//!
//! Each CPU posts its requests in its own slots, so initiators do not queue
//! behind one another: a target that is slow to answer delays only the
//! initiators that sent to it. An initiator that had interrupts enabled waits
//! with them enabled and preemption held off.
//!
//! With one CPU online every entry point costs one atomic load beyond the
//! local invalidation.
//!
//! On aarch64 the `tlbi ...is` forms broadcast in hardware. Each user address
//! space has its own ASID (`arch_impl::aarch64::asid`), so a flush of one
//! space invalidates by that ASID when it has one in the current generation,
//! and across ASIDs when it has no current one.

#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::{tlb, VirtAddr};
#[cfg(target_arch = "x86_64")]
use x86_64::instructions::tlb;
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

/// Flush a single page from the TLB, on every CPU that may cache it.
///
/// This is more efficient than flushing the entire TLB when only
/// a single page mapping has changed.
#[inline]
pub fn flush_page(addr: VirtAddr) {
    tlb::flush(addr);
    #[cfg(target_arch = "x86_64")]
    shootdown::request(shootdown::Request::Page(addr.as_u64()));
}

/// Flush one page of the user address space whose page-table root is `root`,
/// on every CPU that may cache a translation of that space.
///
/// The caller has already changed the descriptor: a CPU that announces `root`
/// after this looks finds the new one when it walks the table.
///
/// ARM64: invalidate by VA for that space's ASID when it has one in the
/// current generation (`ttbr0::user_asid`), otherwise by VA across ASIDs.
#[inline]
pub fn flush_user_page(root: u64, addr: VirtAddr) {
    #[cfg(target_arch = "x86_64")]
    {
        tlb::flush(addr);
        shootdown::request_for_root(shootdown::Request::Page(addr.as_u64()), root);
    }
    #[cfg(target_arch = "aarch64")]
    match crate::arch_impl::aarch64::ttbr0::user_asid(root) {
        Some(asid) => tlb::flush_asid_pages(asid, &[addr.as_u64()]),
        None => tlb::flush(addr),
    }
}

/// Flush every translation of the user address space whose page-table root is
/// `root`, on every CPU that may cache one of them.
///
/// ARM64: invalidate that space's ASID when it has one in the current
/// generation, otherwise the EL1&0 translations of each ASID.
#[inline]
pub fn flush_user_all(root: u64) {
    #[cfg(target_arch = "x86_64")]
    {
        tlb::flush_all();
        shootdown::request_for_root(shootdown::Request::All, root);
    }
    #[cfg(target_arch = "aarch64")]
    match crate::arch_impl::aarch64::ttbr0::user_asid(root) {
        Some(asid) => tlb::flush_asid(asid),
        None => tlb::flush_all(),
    }
}

/// Invalidate intermediate table descriptors before returning their frames.
/// x86's root-targeted full shootdown reloads CR3 on CPUs that may cache the
/// root, dropping paging-structure caches as well as leaf translations.
/// ARM64 invalidates by ASID, which covers cached entries from each level of
/// the walk, for the space's current ASID (`flush_user_all`).
pub fn flush_user_tables(root: u64) {
    flush_user_all(root);
}

/// Invalidate removed user leaves before their frames can be released.
/// x86 uses one root-targeted full shootdown for a multi-page set; ARM64
/// broadcasts the addresses, for the space's ASID or across ASIDs, with one
/// pair of data barriers.
pub fn flush_user_pages(root: u64, pages: &[u64]) {
    if let [page] = pages {
        flush_user_page(root, VirtAddr::new(*page));
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        for &page in pages {
            tlb::flush(VirtAddr::new(page));
        }
        if !pages.is_empty() {
            shootdown::request_for_root(shootdown::Request::All, root);
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if pages.is_empty() {
            return;
        }
        match crate::arch_impl::aarch64::ttbr0::user_asid(root) {
            Some(asid) => tlb::flush_asid_pages(asid, pages),
            None => tlb::flush_pages(pages),
        }
    }
}

/// Announce that this CPU is about to load page-table root `root` into CR3.
/// Called before every CR3 write, so a flush of that address space reaches
/// this CPU from the moment it can cache one of its translations.
#[cfg(target_arch = "x86_64")]
#[inline]
pub fn note_root_load(root: u64) {
    let cpu = if crate::per_cpu::is_initialized() {
        crate::per_cpu::cpu_id()
    } else {
        0
    };
    shootdown::note_root_load(cpu, root);
}

/// `note_root_load` for CPU `cpu`, before its per-CPU data is set up.
#[cfg(target_arch = "x86_64")]
#[inline]
pub fn note_root_load_on(cpu: usize, root: u64) {
    shootdown::note_root_load(cpu, root);
}

/// Flush the entire TLB, on every CPU.
///
/// This forces the CPU to reload all address translations from the page tables.
/// Note: Writing to CR3 also flushes the entire TLB, but this function
/// provides an explicit way to do it.
#[inline]
pub fn flush_all() {
    tlb::flush_all();
    #[cfg(target_arch = "x86_64")]
    shootdown::request(shootdown::Request::All);
}

/// The kernel-unmap flush (E1 plan, 6.5), which invalidates kernel pages,
/// global translations included, on each CPU before the frames behind them
/// are released.
///
/// x86: `tlb_request::KernelUnmap`, which chooses the request (`invlpg` per
/// page, or for more than 32 a CR4.PGE toggle; a CR3 reload would keep the
/// global ones) and runs it on this CPU and then each other online CPU.
/// This module supplies those two deliveries.
#[cfg(target_arch = "x86_64")]
pub type KernelUnmapFlush = crate::memory::tlb_request::KernelUnmap<Cpus>;

#[cfg(target_arch = "x86_64")]
pub const fn kernel_unmap_flush() -> KernelUnmapFlush {
    crate::memory::tlb_request::KernelUnmap(Cpus)
}

/// This CPU and each other online CPU, as the shootdown reaches them.
#[cfg(target_arch = "x86_64")]
pub struct Cpus;

#[cfg(target_arch = "x86_64")]
impl crate::memory::tlb_request::Shootdown for Cpus {
    fn here(&mut self, request: crate::memory::tlb_request::Request) {
        shootdown::execute_here(request);
    }
    fn others(&mut self, request: crate::memory::tlb_request::Request) {
        shootdown::request(request);
    }
}

/// ARM64: `dsb ishst`, `tlbi vaae1is` per page and `dsb ish; isb`, or
/// `tlbi vmalle1is` for each translation; the broadcast TLBI has completed
/// on each CPU when the last barrier does.
#[cfg(target_arch = "aarch64")]
pub type KernelUnmapFlush = Arm64KernelUnmap;

#[cfg(target_arch = "aarch64")]
pub const fn kernel_unmap_flush() -> KernelUnmapFlush {
    Arm64KernelUnmap
}

#[cfg(target_arch = "aarch64")]
pub struct Arm64KernelUnmap;

#[cfg(target_arch = "aarch64")]
impl crate::memory::kva_window::KernelTlb for Arm64KernelUnmap {
    /// The TLBI broadcast is per page and needs no interrupt.
    const POLICY: crate::memory::kva_window::FlushPolicy = crate::memory::kva_window::FlushPolicy::Chunked;

    fn flush_pages(&mut self, pages: &[u64]) {
        tlb::flush_pages(pages);
    }
    fn flush_all(&mut self) {
        tlb::flush_all();
    }
}

/// Ensure TLB consistency after page table switch
///
/// This function should be called after switching page tables (writing to CR3)
/// to ensure all TLB entries are properly invalidated. While writing to CR3
/// flushes the TLB on x86_64, this provides an explicit guarantee and
/// documents the intent. A page-table switch changes only the executing CPU,
/// so this flush is local.
#[inline]
pub fn flush_after_page_table_switch() {
    // On x86_64, writing to CR3 flushes the entire TLB, but we can
    // explicitly flush to be absolutely certain and for documentation
    tlb::flush_all();
}

/// Make every other online CPU stop using the page-table root `root` before
/// its frames are returned (address-space teardown).
///
/// A CPU whose CR3 names `root` (a kernel thread or idle running lazily on a
/// dead process's tables) loads the master kernel PML4 instead, which drops
/// every non-global translation of the old space. A CPU whose saved
/// user-return CR3 names `root` is left alone: its interrupt-return path may
/// already hold that value in a register and would reload it after the NMI,
/// so that shadow is a proof blocker the caller re-checks after this returns,
/// never something this request clears. The executing CPU is the caller's to
/// check, as the retirement proof already does. A CPU that has loaded the
/// master kernel PML4 since it last announced any other root is not asked.
/// Returns after every target has acknowledged.
#[cfg(target_arch = "x86_64")]
pub fn release_root_on_other_cpus(root: u64) {
    shootdown::request_release(root);
}

/// Load the master kernel PML4 on this CPU, which is `cpu`, if it is on
/// another root, and announce it once loaded. For a CPU that will run no user
/// code before its next dispatch: an idle CPU, or a kernel thread. Interrupts
/// are masked across the write and the announcement, so no dispatch loads
/// another root between them. Takes no lock and uses no GS-relative data.
#[cfg(target_arch = "x86_64")]
pub fn load_kernel_root(cpu: usize) {
    use x86_64::registers::control::Cr3;

    let Some(kernel) = crate::memory::kernel_page_table::master_kernel_pml4() else {
        return;
    };
    x86_64::instructions::interrupts::without_interrupts(|| {
        let (loaded, flags) = Cr3::read();
        if loaded != kernel {
            // SAFETY: the master kernel PML4 maps every kernel address; the
            // user half of the root it replaces is not used before the next
            // dispatch, which loads its own root.
            unsafe { Cr3::write(kernel, flags) };
        }
        shootdown::note_kernel_root_loaded(cpu, kernel.start_address().as_u64());
    });
}

#[cfg(target_arch = "x86_64")]
pub use shootdown::shootdown_nmi_handler;
#[cfg(target_arch = "x86_64")]
pub(crate) use shootdown::{request_ahci_lapic_sample, request_cpu_progress};

#[cfg(target_arch = "x86_64")]
mod shootdown {
    use core::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicU8, Ordering};

    use x86_64::structures::idt::InterruptStackFrame;

    use crate::arch_impl::x86_64::{apic, smp};
    use crate::memory::tlb_request;
    use crate::task::scheduler::MAX_CPUS;

    pub(super) use tlb_request::Request;

    /// A CPU that has announced no root yet: it may hold any.
    const UNKNOWN_ROOT: u64 = u64::MAX;
    const ROOT_MASK: u64 = !0xfff;
    /// Set in an announcement made after the CR3 write it names, which only
    /// the master kernel PML4's is (`note_kernel_root_loaded`): the CPU has
    /// already left whatever root it was on.
    const KERNEL_ROOT_LOADED: u64 = 1;

    /// The page-table root each CPU last announced before a CR3 write.
    static LOADED_ROOT: [AtomicU64; MAX_CPUS] =
        [const { AtomicU64::new(UNKNOWN_ROOT) }; MAX_CPUS];

    /// Record that `cpu` is about to load `root`. A full barrier, so the
    /// announcement is visible before the CR3 write lets the CPU walk the
    /// table: an initiator that changes a descriptor and then misses this
    /// announcement is ordered before the walk, which sees the change.
    pub(super) fn note_root_load(cpu: usize, root: u64) {
        if cpu < MAX_CPUS {
            LOADED_ROOT[cpu].swap(root & ROOT_MASK, Ordering::SeqCst);
        }
    }

    /// Record that `cpu` has loaded the master kernel PML4 `root`.
    pub(super) fn note_kernel_root_loaded(cpu: usize, root: u64) {
        if cpu < MAX_CPUS {
            LOADED_ROOT[cpu].swap((root & ROOT_MASK) | KERNEL_ROOT_LOADED, Ordering::SeqCst);
        }
    }

    /// `cpu`'s `next_cr3` and `saved_process_cr3`: the roots its
    /// interrupt-return stubs load or restore. Both 0 before per-CPU setup.
    fn return_roots(cpu: usize) -> Option<(u64, u64)> {
        let data = crate::per_cpu::cpu_data(cpu);
        if data.is_null() {
            return None;
        }
        // SAFETY: `data` is CPU `cpu`'s slot of the static per-CPU array; the
        // two fields are word-sized and read without tearing.
        Some(unsafe {
            (
                (&raw const (*data).next_cr3).read_volatile(),
                (&raw const (*data).saved_process_cr3).read_volatile(),
            )
        })
    }

    fn names_root(value: u64, root: u64) -> bool {
        value != 0 && (value & ROOT_MASK) == root
    }

    /// Whether `cpu` may hold a translation of the address space `root`: it
    /// announced that root (or none yet), the interrupt-return stub is about
    /// to load it (`next_cr3`), or the stub restores it (`saved_process_cr3`).
    fn may_hold(cpu: usize, root: u64) -> bool {
        let loaded = LOADED_ROOT[cpu].load(Ordering::SeqCst);
        if loaded == UNKNOWN_ROOT || loaded & ROOT_MASK == root {
            return true;
        }
        return_roots(cpu).map_or(true, |(next, saved)| {
            names_root(next, root) || names_root(saved, root)
        })
    }

    /// Whether `cpu` may have `root` in CR3 or load it on an interrupt return.
    /// Stricter than `may_hold`, because a root's frames are freed once its
    /// release has been answered: an announcement can run ahead of the CR3
    /// write it names, and an abandoned dispatch leaves the CPU on the root it
    /// had, so only a CPU that has loaded the master kernel PML4 since its
    /// last announcement of any other root is known to be off `root`.
    fn may_have_loaded(cpu: usize, root: u64) -> bool {
        let loaded = LOADED_ROOT[cpu].load(Ordering::SeqCst);
        if loaded == UNKNOWN_ROOT || loaded & KERNEL_ROOT_LOADED == 0 {
            return true;
        }
        return_roots(cpu).map_or(true, |(next, saved)| {
            names_root(next, root) || names_root(saved, root)
        })
    }

    /// Request slots: two per CPU. Slot `2 * cpu` is used by a caller that had
    /// interrupts enabled and waits with them enabled; slot `2 * cpu + 1` by
    /// a caller with them masked, or in interrupt context, which waits with
    /// them masked. A wait in the first can be interrupted by a handler that
    /// sends a request of its own from the second; nothing interrupts a wait
    /// in the second except an NMI, and NMI handlers send no request.
    const SLOTS: usize = 2 * MAX_CPUS;
    const _: () = assert!(SLOTS <= 64);
    static REQUEST_KIND: [AtomicU8; SLOTS] = [const { AtomicU8::new(0) }; SLOTS];
    static REQUEST_ARG: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
    /// Per target CPU, bit `slot` is set while that slot's request is
    /// outstanding there. Set by the initiator; cleared by the target once its
    /// invalidation is done.
    static PENDING: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
    // Diagnostics share the flight flag and final pending recheck with
    // shootdowns, but own no invalidation slot.
    const CPU_PROGRESS: u64 = 1 << 63;
    const AHCI_LAPIC_SAMPLE: u64 = 1 << 62;
    const _: () = assert!(SLOTS <= 62);

    pub(crate) fn request_cpu_progress(cpu: usize, post: impl FnOnce() -> bool) {
        request_diagnostic(cpu, CPU_PROGRESS, post);
    }

    pub(crate) fn request_ahci_lapic_sample(cpu: usize, post: impl FnOnce() -> bool) {
        request_diagnostic(cpu, AHCI_LAPIC_SAMPLE, post);
    }

    fn request_diagnostic(cpu: usize, kind: u64, post: impl FnOnce() -> bool) {
        if let Some(destination) = smp::cpu_apic_id(cpu) {
            apic::try_diagnostic_nmi(destination, || {
                if !post() {
                    return false;
                }
                PENDING[cpu].fetch_or(kind, Ordering::SeqCst);
                !NMI_IN_FLIGHT[cpu].swap(true, Ordering::SeqCst)
            });
        }
    }

    /// NMIs that found no request addressed to their CPU.
    static UNCLAIMED_NMIS: AtomicU64 = AtomicU64::new(0);

    /// Per target CPU, set while a shootdown NMI sent to it has not finished
    /// being handled there. An initiator sends an NMI only when it is the one
    /// to set this, so at most one shootdown NMI is in flight to a CPU, and
    /// two of them never coalesce into one delivery: each is taken exactly
    /// once. An initiator that finds it set sends nothing; the delivery that
    /// clears it services every request posted before the clear
    /// (`shootdown_nmi_handler`).
    /// claim-lint:ok: the protocol is this flag's swap in `post_and_wait` and
    /// the clear-and-recheck in `shootdown_nmi_handler`, in this file (#1715).
    static NMI_IN_FLIGHT: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];

    /// An online CPU that has not acknowledged within this long is not going
    /// to: it is wedged with NMIs blocked, and the kernel stops rather than
    /// free memory that CPU may still translate to.
    const ACK_TIMEOUT_SECONDS: u64 = 5;

    /// Carry out `request` on this CPU, as a target would.
    pub(super) fn execute_here(request: Request) {
        let cpu = if crate::per_cpu::is_initialized() {
            crate::per_cpu::cpu_id()
        } else {
            0
        };
        let (kind, arg) = tlb_request::encode(request);
        // SAFETY: the caller keeps what the request names live.
        unsafe { tlb_request::execute(kind, arg, &mut ThisCpu(cpu)) };
    }

    /// Deliver `request` to every other online CPU and wait for every
    /// acknowledgement. One atomic load when only this CPU is online.
    pub(super) fn request(request: Request) {
        deliver(request, |_| true);
    }

    /// Deliver `request` to every other online CPU that may hold a translation
    /// of the address space `root`, and wait for those acknowledgements.
    pub(super) fn request_for_root(request: Request, root: u64) {
        // The descriptor change is ordered before every announcement read.
        fence(Ordering::SeqCst);
        let root = root & ROOT_MASK;
        deliver(request, |cpu| may_hold(cpu, root));
    }

    /// Ask every other online CPU that may still have `root` loaded to leave
    /// it, and wait for those acknowledgements.
    pub(super) fn request_release(root: u64) {
        fence(Ordering::SeqCst);
        let root = root & ROOT_MASK;
        deliver(Request::ReleaseRoot(root), |cpu| may_have_loaded(cpu, root));
    }

    /// Deliver `request` to the other online CPUs `targeted` selects.
    fn deliver(request: Request, targeted: impl Fn(usize) -> bool) {
        if smp::cpus_online() <= 1 {
            return;
        }
        let (kind, arg) = tlb_request::encode(request);

        // Preemption held off keeps this thread on this CPU, and so on its
        // slot, while it waits with interrupts enabled.
        let interruptible = x86_64::instructions::interrupts::are_enabled()
            && crate::per_cpu::is_initialized()
            && !crate::per_cpu::in_irq_context();
        if interruptible {
            crate::per_cpu::preemption_hold();
            post_and_wait(kind, arg, &targeted, 0);
            crate::per_cpu::preemption_release();
        } else {
            x86_64::instructions::interrupts::without_interrupts(|| {
                post_and_wait(kind, arg, &targeted, 1)
            });
        }
    }

    /// Post one request in this CPU's slot `level`, NMI each target and wait
    /// for all of them to acknowledge.
    fn post_and_wait(kind: u8, arg: u64, targeted: &impl Fn(usize) -> bool, level: usize) {
        use crate::arch_impl::PerCpuOps;
        let me = crate::arch_impl::x86_64::percpu::X86PerCpu::cpu_id() as usize;

        let targets = (0..MAX_CPUS)
            .filter(|&cpu| cpu != me && smp::is_cpu_online(cpu) && targeted(cpu))
            .fold(0u64, |mask, cpu| mask | 1 << cpu);
        if targets == 0 {
            return;
        }

        let slot = 2 * me + level;
        let bit = 1u64 << slot;
        REQUEST_KIND[slot].store(kind, Ordering::Relaxed);
        REQUEST_ARG[slot].store(arg, Ordering::Relaxed);
        for cpu in (0..MAX_CPUS).filter(|cpu| targets & (1 << cpu) != 0) {
            PENDING[cpu].fetch_or(bit, Ordering::Release);
        }
        // The request words and every PENDING bit are visible before any
        // target can take its NMI; `send_ipi` also fences before the ICR
        // write.
        fence(Ordering::SeqCst);

        for cpu in (0..MAX_CPUS).filter(|cpu| targets & (1 << cpu) != 0) {
            let apic_id = smp::cpu_apic_id(cpu)
                .unwrap_or_else(|| panic!("TLB shootdown: online CPU {} has no APIC id", cpu));
            // Ordered after this slot's PENDING bit: a delivery that is in
            // flight, or that later clears the flag, reads that bit.
            if NMI_IN_FLIGHT[cpu].swap(true, Ordering::SeqCst) {
                continue;
            }
            if let Err(reason) = apic::send_ipi(apic_id, apic::Ipi::Nmi) {
                panic!("TLB shootdown: NMI to CPU {} failed: {}", cpu, reason);
            }
        }

        let deadline = crate::arch_impl::x86_64::timer::rdtsc()
            + crate::arch_impl::x86_64::timer::frequency_hz() * ACK_TIMEOUT_SECONDS;
        for cpu in (0..MAX_CPUS).filter(|cpu| targets & (1 << cpu) != 0) {
            while PENDING[cpu].load(Ordering::Acquire) & bit != 0 {
                if crate::arch_impl::x86_64::timer::rdtsc() > deadline {
                    panic!(
                        "TLB shootdown: CPU {} did not acknowledge within {} s",
                        cpu, ACK_TIMEOUT_SECONDS
                    );
                }
                core::hint::spin_loop();
            }
        }
    }

    /// The NMI handler: carry out every request addressed to this CPU, and
    /// acknowledge each.
    ///
    /// No lock, no allocation, no GS-relative access: the NMI may have
    /// interrupted any instruction, including an entry stub before its GS
    /// handling. The CPU is found from its local APIC id.
    ///
    /// The delivery that finds `NMI_IN_FLIGHT` set takes the one shootdown
    /// NMI in flight here as its own, and clears the flag on its way out.
    /// After the clear it reads PENDING again: an initiator that found the
    /// flag set and sent nothing posted its request before this clear, so the
    /// read sees it. A delivery that finds the flag clear is not a shootdown
    /// NMI and is reported, whatever it finds pending. When an external NMI
    /// arrives while a shootdown NMI is in flight, the first delivery takes
    /// the shootdown's place and the second is reported, so each NMI from
    /// outside is reported once unless the hardware merges it with a
    /// shootdown NMI into one delivery.
    /// claim-lint:ok: the protocol is `NMI_IN_FLIGHT`'s swap in `post_and_wait`
    /// and the loop below, in this file (#1715).
    pub extern "x86-interrupt" fn shootdown_nmi_handler(frame: InterruptStackFrame) {
        let own: u64;
        unsafe { core::arch::asm!("mov {}, rbp", out(reg) own, options(nomem, nostack)) };
        let sampled = crate::arch_impl::x86_64::sampler::take(&frame, unsafe { *(own as *const u64) });
        crate::syscall::reboot::park_if_halting();
        let apic_id = apic::active().then(apic::id);
        let Some(cpu) = apic_id.and_then(smp::cpu_of_apic_id) else {
            UNCLAIMED_NMIS.fetch_add(1, Ordering::Relaxed);
            crate::arch_impl::x86_64::nmi_report::unclaimed(&frame, None, apic_id);
            return;
        };
        let shootdown = NMI_IN_FLIGHT[cpu].load(Ordering::SeqCst);
        if !shootdown && (sampled || crate::arch_impl::x86_64::sampler::used()) {
            return;
        }
        if !shootdown {
            // Not a shootdown: the NMI came from outside the kernel.
            UNCLAIMED_NMIS.fetch_add(1, Ordering::Relaxed);
            crate::arch_impl::x86_64::nmi_report::unclaimed(&frame, Some(cpu), apic_id);
        }

        service(cpu, &frame);
        if !shootdown {
            return;
        }
        loop {
            NMI_IN_FLIGHT[cpu].store(false, Ordering::SeqCst);
            if PENDING[cpu].load(Ordering::SeqCst) == 0 {
                return;
            }
            // A request posted before the clear. If another initiator has
            // set the flag since, its NMI is held until this handler returns
            // and services it then.
            if NMI_IN_FLIGHT[cpu].swap(true, Ordering::SeqCst) {
                return;
            }
            service(cpu, &frame);
        }
    }

    /// Carry out and acknowledge the requests pending on `cpu`, which is
    /// this CPU.
    fn service(cpu: usize, frame: &InterruptStackFrame) {
        let pending = PENDING[cpu].load(Ordering::SeqCst);
        for slot in (0..SLOTS).filter(|slot| pending & (1 << slot) != 0) {
            let arg = REQUEST_ARG[slot].load(Ordering::Relaxed);
            let kind = REQUEST_KIND[slot].load(Ordering::Relaxed);
            // SAFETY: the initiator encoded the slot and keeps what it names
            // live until this CPU clears its PENDING bit below.
            unsafe { tlb_request::execute(kind, arg, &mut ThisCpu(cpu)) };
        }
        PENDING[cpu].fetch_and(!pending, Ordering::Release);
        if pending & CPU_PROGRESS != 0 {
            crate::task::cpu_progress::record_nmi(cpu, frame);
        }
        if pending & AHCI_LAPIC_SAMPLE != 0 {
            crate::drivers::ahci::record_lapic_sample(cpu, frame);
        }
    }

    /// The executing CPU, which is the CPU numbered `.0`. No lock, no
    /// allocation and no GS-relative access, so the NMI handler may use it.
    struct ThisCpu(usize);

    impl tlb_request::TlbOps for ThisCpu {
        fn invlpg(&mut self, va: u64) {
            x86_64::instructions::tlb::flush(x86_64::VirtAddr::new(va));
        }
        fn reload_cr3(&mut self) {
            x86_64::instructions::tlb::flush_all();
        }
        fn toggle_global_pages(&mut self) {
            // The same sequence as `arch_impl::x86_64::pat`'s TLB flush (SDM
            // vol. 3A §4.10.4.1).
            const PGE: u64 = 1 << 7;
            let cr4: u64;
            // SAFETY: CR4 is rewritten with PGE cleared and then its own
            // value, which changes only which translations the TLB keeps.
            unsafe {
                core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack));
                if cr4 & PGE != 0 {
                    core::arch::asm!("mov cr4, {}", in(reg) cr4 & !PGE, options(nostack));
                    core::arch::asm!("mov cr4, {}", in(reg) cr4, options(nostack));
                } else {
                    x86_64::instructions::tlb::flush_all();
                }
            }
        }
        fn release_root(&mut self, root: u64) {
            release_root(self.0, root);
        }
    }

    /// Leave `root` on this CPU, which is `cpu`.
    ///
    /// A saved user-return CR3 naming `root` means this CPU is still running,
    /// or returning to, a thread of that address space: its return stub reads
    /// that shadow into a register and then loads CR3 from it, so an NMI that
    /// lands between the two cannot stop the reload. Such a CPU is left
    /// untouched and the shadow stays visible; the initiator's proof treats it
    /// as a blocker. Otherwise nothing on this CPU will load `root` again
    /// (dead threads are never dispatched), and leaving it is final.
    fn release_root(cpu: usize, root: u64) {
        use x86_64::registers::control::Cr3;

        let data = crate::per_cpu::cpu_data(cpu);
        // SAFETY: `cpu` is this CPU, found from its APIC id; the field is only
        // written by this CPU, and NMIs do not nest.
        let saved = unsafe { (&raw const (*data).saved_process_cr3).read_volatile() };
        if names_root(saved, root & ROOT_MASK) {
            return;
        }

        let root = root & ROOT_MASK;
        let (loaded, flags) = Cr3::read();
        if !names_root(loaded.start_address().as_u64(), root) {
            return;
        }
        if let Some(kernel) = crate::memory::kernel_page_table::master_kernel_pml4() {
            // SAFETY: the master kernel PML4 maps every kernel address the
            // interrupted code can be using; a dead process's user half is
            // what this CPU stops seeing.
            unsafe { Cr3::write(kernel, flags) };
            // Only while the announcement still names `root`: the interrupted
            // code may have announced the root it is about to load, and that
            // announcement stays true once it does.
            let _ = LOADED_ROOT[cpu].compare_exchange(
                root,
                kernel.start_address().as_u64() | KERNEL_ROOT_LOADED,
                Ordering::SeqCst,
                Ordering::Relaxed,
            );
        }
    }
}
