//! ARM64 SMP (Symmetric Multi-Processing) support.
//!
//! This module handles bringing up secondary CPUs on ARM64 using PSCI
//! (Power State Coordination Interface). All supported hypervisors
//! (QEMU, Parallels, VMware) implement PSCI via HVC calls.
//!
//! Flow:
//! 1. CPU 0 probes CPUs 1..MAX_CPUS via `release_cpu()` (PSCI CPU_ON)
//! 2. PSCI firmware starts each target CPU at `secondary_cpu_entry` (boot.S)
//! 3. boot.S sets up stack, MMU, and calls `secondary_cpu_entry_rust()`
//! 4. Rust entry initializes per-CPU data, GIC, timer, creates idle thread

use core::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};

/// Maximum number of CPUs supported.
pub const MAX_CPUS: usize = 8;

const PSCI_CPU_ON_MAX_ATTEMPTS: usize = 4;
const PSCI_CPU_ON_RETRY_BACKOFF_MICROSECONDS: u64 = 500;
const PSCI_CPU_ON_BACKOFF_ITERATION_CAP: usize = 1_000_000;
const PSCI_RETURN_SUCCESS: i64 = 0;
const PSCI_RETURN_NOT_SUPPORTED: i64 = -1;
const PSCI_RETURN_INVALID_PARAMS: i64 = -2;
const PSCI_RETURN_DENIED: i64 = -3;
const PSCI_RETURN_ALREADY_ON: i64 = -4;
const PSCI_RETURN_ON_PENDING: i64 = -5;
const PSCI_RETURN_INTERNAL_FAILURE: i64 = -6;
const PSCI_RETURN_NOT_PRESENT: i64 = -7;
const PSCI_RETURN_INVALID_ADDRESS: i64 = -9;
const PSCI_RETURN_NOT_ATTEMPTED: i64 = i64::MIN;

static LAST_PSCI_RETURN_CODE: [AtomicI64; MAX_CPUS] =
    [const { AtomicI64::new(PSCI_RETURN_NOT_ATTEMPTED) }; MAX_CPUS];

/// PSCI function IDs (SMCCC compliant).
const PSCI_CPU_ON_64: u64 = 0xC400_0003;
const PSCI_CPU_ON_32: u64 = 0x8400_0003;
const PSCI_AFFINITY_INFO_64: u64 = 0xC400_0004;

extern "C" {
    /// Physical address of secondary_cpu_entry, stored in .rodata by boot.S.
    /// We cannot reference secondary_cpu_entry directly from Rust because it lives
    /// in .text.boot (low physical memory) while Rust code is in high-half virtual
    /// memory — the ~1 TiB gap exceeds the ADRP relocation range (+/- 4 GiB).
    static SECONDARY_CPU_ENTRY_PHYS: u64;

    /// Pointers to SMP_TTBR0_PHYS / SMP_TTBR1_PHYS / SMP_MAIR_PHYS / SMP_TCR_PHYS
    /// variables (in .bss.boot). Secondary CPUs read these to get the correct
    /// page table addresses and MMU configuration.
    static SMP_TTBR0_PTR: u64;
    static SMP_TTBR1_PTR: u64;
    static SMP_MAIR_PTR: u64;
    static SMP_TCR_PTR: u64;

    /// Pointer to SMP_STACK_BASE_PHYS (in .bss.boot). CPU 0 writes the
    /// physical base address of the per-CPU stack region here before PSCI CPU_ON.
    /// On QEMU/Parallels: 0x4300_0000; on VMware: 0x8300_0000.
    static SMP_STACK_BASE_PTR: u64;
}

/// Write CPU 0's actual MMU configuration to .bss.boot variables so
/// secondary CPUs can replicate the exact same setup.
///
/// Stores TTBR0, TTBR1, MAIR_EL1, and TCR_EL1 values.
/// On QEMU, these come from boot.S's setup_mmu. On Parallels, they come
/// from the UEFI loader's page_tables module (different TCR, different TTBRs).
/// Secondary CPUs in boot.S read these to configure MMU identically to CPU 0.
///
/// Includes cache clean + DSB so values are visible to secondary CPUs
/// which start with MMU off (uncached reads from physical memory).
///
/// Must be called before the first `release_cpu()` call.
pub fn set_smp_ttbrs() {
    // Helper: write a u64 to a .bss.boot variable via .rodata pointer indirection,
    // then clean the cache line so uncached readers (secondary CPUs) see it.
    unsafe fn write_bss_boot_var(ptr_ro: &u64, value: u64) {
        let var_phys = core::ptr::read_volatile(ptr_ro);
        let var_virt = (var_phys + 0xFFFF_0000_0000_0000u64) as *mut u64;
        core::ptr::write_volatile(var_virt, value);
        core::arch::asm!(
            "dc cvac, {addr}",
            addr = in(reg) var_virt,
            options(nostack),
        );
    }

    unsafe {
        let ttbr0: u64;
        let ttbr1: u64;
        let mair: u64;
        let tcr: u64;
        core::arch::asm!(
            "mrs {}, ttbr0_el1",
            "mrs {}, ttbr1_el1",
            "mrs {}, mair_el1",
            "mrs {}, tcr_el1",
            out(reg) ttbr0,
            out(reg) ttbr1,
            out(reg) mair,
            out(reg) tcr,
            options(nomem, nostack),
        );

        write_bss_boot_var(&SMP_TTBR0_PTR, ttbr0);
        write_bss_boot_var(&SMP_TTBR1_PTR, ttbr1);
        write_bss_boot_var(&SMP_MAIR_PTR, mair);
        write_bss_boot_var(&SMP_TCR_PTR, tcr);

        // Single DSB to ensure all cache cleans complete
        core::arch::asm!("dsb ish", options(nostack),);
    }
}

/// Set the physical base address of the per-CPU stack region.
/// Must be called before `release_cpu()`.
///
/// The stack base is `ram_base + 0x0300_0000` (48MB into RAM, after kernel image + BSS).
/// On QEMU/Parallels (ram at 0x40000000): 0x4300_0000.
/// On VMware (ram at 0x80000000): 0x8300_0000.
pub fn set_stack_base_phys(addr: u64) {
    unsafe {
        let phys = core::ptr::read_volatile(&SMP_STACK_BASE_PTR);
        let virt = phys + 0xFFFF_0000_0000_0000u64;
        let ptr = virt as *mut u64;
        core::ptr::write_volatile(ptr, addr);
        core::arch::asm!(
            "dc cvac, {addr}",
            "dsb ish",
            addr = in(reg) ptr,
            options(nostack),
        );
    }
}

/// How many CPUs are online, and by that which: CPUs 0 to `CPUS_ONLINE` - 1. The
/// scheduler places threads by the number alone, so a CPU may join only when all
/// below it have (`wait_to_join`). One word answers both questions, so the two
/// answers never differ.
static CPUS_ONLINE: AtomicU64 = AtomicU64::new(1);

const BRINGUP_STAGE_NOT_STARTED: u32 = 0;
const BRINGUP_STAGE_RUST_ENTRY: u32 = 1;
const BRINGUP_STAGE_PER_CPU_DATA_INITIALIZED: u32 = 2;
const BRINGUP_STAGE_KERNEL_PAGE_TABLE_RECORDED: u32 = 3;
const BRINGUP_STAGE_KERNEL_STACK_RECORDED: u32 = 4;
const BRINGUP_STAGE_ENTERING_GIC_CPU_INTERFACE_INIT: u32 = 5;
const BRINGUP_STAGE_GIC_CPU_INTERFACE_INITIALIZED: u32 = 6;
const BRINGUP_STAGE_ENTERING_TIMER_INIT: u32 = 7;
const BRINGUP_STAGE_TIMER_INITIALIZED: u32 = 8;
const BRINGUP_STAGE_ALLOCATING_IDLE_THREAD: u32 = 9;
const BRINGUP_STAGE_IDLE_THREAD_ALLOCATED: u32 = 10;
const BRINGUP_STAGE_REGISTERING_IDLE_THREAD: u32 = 11;
const BRINGUP_STAGE_IDLE_THREAD_REGISTERED: u32 = 12;
const BRINGUP_STAGE_INTERRUPT_HANDOFF_READY: u32 = 13;
const BRINGUP_STAGE_ONLINE: u32 = 14;

/// One cache-line-isolated bring-up stage for a single CPU.
///
/// This is intentionally present in production builds: the plain kernel uses
/// the same bounded SMP online wait and needs an actionable cold-boot wedge
/// location. These stores execute only during one-time secondary bring-up.
///
/// Secondary CPUs publish stages concurrently while CPU 0 samples them. If
/// adjacent stages share a cache line, those stores invalidate one another and
/// CPU 0's reads contend with every secondary on the same line, delaying the
/// bring-up this diagnostic is meant to observe.
#[repr(C, align(64))]
struct CpuBringupStage {
    value: AtomicU32,
    _padding: [u8; 60],
}

impl CpuBringupStage {
    const fn new() -> Self {
        Self {
            value: AtomicU32::new(BRINGUP_STAGE_NOT_STARTED),
            _padding: [0; 60],
        }
    }
}

const _: () = assert!(
    core::mem::size_of::<CpuBringupStage>() == 64,
    "CpuBringupStage must occupy exactly one cache line"
);
const _: () = assert!(
    core::mem::align_of::<CpuBringupStage>() == 64,
    "CpuBringupStage must be cache-line aligned"
);

static CPU_BRINGUP_STAGE: [CpuBringupStage; MAX_CPUS] =
    [const { CpuBringupStage::new() }; MAX_CPUS];

#[inline(always)]
fn set_bringup_stage(cpu_id: usize, stage: u32) {
    if let Some(cpu_stage) = CPU_BRINGUP_STAGE.get(cpu_id) {
        cpu_stage.value.store(stage, Ordering::Release);
    }
}

/// Return the most recently published bring-up stage for one CPU.
pub fn bringup_stage_of(cpu_id: usize) -> u32 {
    CPU_BRINGUP_STAGE
        .get(cpu_id)
        .map(|stage| stage.value.load(Ordering::Acquire))
        .unwrap_or(BRINGUP_STAGE_NOT_STARTED)
}

/// Return the static diagnostic name for a bring-up stage.
pub fn bringup_stage_name(stage: u32) -> &'static str {
    match stage {
        BRINGUP_STAGE_NOT_STARTED => "not-started",
        BRINGUP_STAGE_RUST_ENTRY => "rust-entry",
        BRINGUP_STAGE_PER_CPU_DATA_INITIALIZED => "per-cpu-data-initialized",
        BRINGUP_STAGE_KERNEL_PAGE_TABLE_RECORDED => "kernel-page-table-recorded",
        BRINGUP_STAGE_KERNEL_STACK_RECORDED => "kernel-stack-recorded",
        BRINGUP_STAGE_ENTERING_GIC_CPU_INTERFACE_INIT => "entering-gic-cpu-interface-init",
        BRINGUP_STAGE_GIC_CPU_INTERFACE_INITIALIZED => "gic-cpu-interface-initialized",
        BRINGUP_STAGE_ENTERING_TIMER_INIT => "entering-timer-init",
        BRINGUP_STAGE_TIMER_INITIALIZED => "timer-initialized",
        BRINGUP_STAGE_ALLOCATING_IDLE_THREAD => "allocating-idle-thread",
        BRINGUP_STAGE_IDLE_THREAD_ALLOCATED => "idle-thread-allocated",
        BRINGUP_STAGE_REGISTERING_IDLE_THREAD => "registering-idle-thread",
        BRINGUP_STAGE_IDLE_THREAD_REGISTERED => "idle-thread-registered",
        BRINGUP_STAGE_INTERRUPT_HANDOFF_READY => "interrupt-handoff-ready",
        BRINGUP_STAGE_ONLINE => "online",
        _ => "unknown",
    }
}

/// Sum the monotonic per-CPU bring-up stages into one progress signal.
pub fn bringup_progress() -> u64 {
    CPU_BRINGUP_STAGE
        .iter()
        .map(|stage| u64::from(stage.value.load(Ordering::Acquire)))
        .sum()
}

/// Issue a PSCI CPU_ON call via HVC to start a secondary CPU.
///
/// Arguments:
/// - `target_cpu`: the target CPU's affinity, as MPIDR_EL1 has it (`gic::cpu_affinity`)
/// - `entry_point`: Physical address where the CPU starts executing
/// - `context_id`: Value passed in x0 to the new CPU (we use cpu_id)
///
/// Returns PSCI status: 0 = SUCCESS, negative = error.
fn psci_cpu_on(target_cpu: u64, entry_point: u64, context_id: u64) -> i64 {
    let ret: i64;
    unsafe {
        core::arch::asm!(
            "hvc #0",
            inout("x0") PSCI_CPU_ON_64 => ret,
            in("x1") target_cpu,
            in("x2") entry_point,
            in("x3") context_id,
            options(nomem, nostack),
        );
    }
    ret
}

/// PSCI CPU_ON with 32-bit function ID via HVC.
fn psci_cpu_on_32(target_cpu: u64, entry_point: u64, context_id: u64) -> i64 {
    let ret: i64;
    unsafe {
        core::arch::asm!(
            "hvc #0",
            inout("x0") PSCI_CPU_ON_32 => ret,
            in("x1") target_cpu,
            in("x2") entry_point,
            in("x3") context_id,
            options(nomem, nostack),
        );
    }
    ret
}

/// PSCI AFFINITY_INFO via HVC, asking about affinity level 0 of `mpidr`.
///
/// Returns 0 (ON), 1 (OFF) or 2 (ON_PENDING) for a processor the firmware
/// knows, INVALID_PARAMETERS for an MPIDR that names no processor.
fn psci_affinity_info(mpidr: u64) -> i64 {
    let ret: i64;
    unsafe {
        core::arch::asm!(
            "hvc #0",
            inout("x0") PSCI_AFFINITY_INFO_64 => ret,
            in("x1") mpidr,
            in("x2") 0u64,
            options(nomem, nostack),
        );
    }
    ret
}

/// Count the processors PSCI knows by asking AFFINITY_INFO about every
/// Aff1.Aff0 pair, a cluster at a time, until a whole cluster answers
/// INVALID_PARAMETERS for every Aff0. The bounds are the architectural
/// width of the two affinity fields, not a CPU count.
///
/// Only called on QEMU: there an absent MPIDR is answered INVALID_PARAMETERS.
/// Parallels' PSCI is not asked about absent processors (a CPU_ON for one
/// blocks forever), and its count comes from the MADT instead.
fn psci_enumerated_cpus() -> u64 {
    let mut total = 0u64;
    for aff1 in 0u64..=0xFF {
        let mut in_cluster = 0u64;
        for aff0 in 0u64..=0xFF {
            if psci_affinity_info((aff1 << 8) | aff0) >= 0 {
                in_cluster += 1;
            }
        }
        if in_cluster == 0 {
            break;
        }
        total += in_cluster;
    }
    total
}

/// The number of processors the firmware reports, and where that came from.
///
/// QEMU boots the kernel directly and passes no device tree to an ELF image,
/// so its count is PSCI's own enumeration. Parallels and VMware boot through
/// the UEFI loader, which counts the enabled GICC entries of the firmware's
/// MADT. 0 means the firmware reported nothing usable.
pub fn reported_cpus() -> (u64, &'static str) {
    if crate::platform_config::is_qemu() {
        (psci_enumerated_cpus(), "psci")
    } else {
        (crate::platform_config::firmware_cpu_count(), "madt")
    }
}

fn psci_cpu_on_was_accepted(ret: i64) -> bool {
    matches!(ret, PSCI_RETURN_SUCCESS | PSCI_RETURN_ON_PENDING)
}

fn psci_cpu_on_failure_is_transient(ret: i64) -> bool {
    matches!(ret, PSCI_RETURN_DENIED | PSCI_RETURN_INTERNAL_FAILURE)
}

/// Choose the raw status that best explains one failed HVC64/HVC32 attempt.
///
/// ALREADY_ON is retained first because the caller must not count that firmware
/// claim as a launch without a local online publication. Otherwise a transient
/// result is retained so the retrying conduit remains visible even when the
/// other conduit is permanently unsupported. HVC32 is the final fallback.
fn psci_cpu_on_attempt_failure(hvc64_ret: i64, hvc32_ret: i64) -> i64 {
    if hvc64_ret == PSCI_RETURN_ALREADY_ON {
        hvc64_ret
    } else if hvc32_ret == PSCI_RETURN_ALREADY_ON {
        hvc32_ret
    } else if psci_cpu_on_failure_is_transient(hvc64_ret) {
        hvc64_ret
    } else if psci_cpu_on_failure_is_transient(hvc32_ret) {
        hvc32_ret
    } else {
        hvc32_ret
    }
}

fn psci_cpu_on_retry_backoff() {
    let reported_frequency_hz = crate::arch_impl::aarch64::timer::frequency_hz();
    let frequency_hz = if reported_frequency_hz == 0 {
        // P17/P19 in docs/polling-allowlist.md deliberately use a short 1MHz
        // boot fallback. P20 instead fails closed because its deadlines protect
        // host harnesses.
        super::timer::BOOT_COUNTER_FALLBACK_FREQUENCY_HZ
    } else {
        reported_frequency_hz
    };
    let backoff_ticks = (frequency_hz
        .saturating_mul(PSCI_CPU_ON_RETRY_BACKOFF_MICROSECONDS)
        / 1_000_000)
        .max(1);
    let start = crate::arch_impl::aarch64::timer::rdtsc();
    for _ in 0..PSCI_CPU_ON_BACKOFF_ITERATION_CAP {
        if super::timer::elapsed_ticks(crate::arch_impl::aarch64::timer::rdtsc(), start)
            >= backoff_ticks
        {
            break;
        }
        core::hint::spin_loop();
    }
}

/// Release a secondary CPU using PSCI CPU_ON.
///
/// The CPU will start executing at `secondary_cpu_entry` in boot.S,
/// which sets up the stack and MMU, then calls `secondary_cpu_entry_rust(cpu_id)`.
///
/// Returns 0 for PSCI `SUCCESS` or `ON_PENDING`. `ALREADY_ON` is accepted only
/// after this kernel's per-CPU online flag independently proves that the expected
/// secondary entry path completed; otherwise it remains a distinct failure.
/// Other negative PSCI results are returned. The raw final code is preserved for
/// diagnostics through [`last_psci_return_code()`].
pub fn release_cpu(cpu_id: usize) -> i64 {
    if cpu_id >= MAX_CPUS {
        return PSCI_RETURN_INVALID_PARAMS;
    }
    LAST_PSCI_RETURN_CODE[cpu_id].store(PSCI_RETURN_NOT_ATTEMPTED, Ordering::Release);
    if cpu_id == 0 {
        LAST_PSCI_RETURN_CODE[cpu_id].store(PSCI_RETURN_INVALID_PARAMS, Ordering::Release);
        return PSCI_RETURN_INVALID_PARAMS;
    }

    // Get the physical address of the secondary entry point in boot.S.
    // SECONDARY_CPU_ENTRY_PHYS holds the linker address (base 0x40200000).
    // On VMware, RAM starts at 0x80000000, so the actual physical address
    // is offset by ram_base_offset (0x40000000).
    let entry_phys = unsafe { core::ptr::read_volatile(&SECONDARY_CPU_ENTRY_PHYS) }
        + crate::platform_config::ram_base_offset();

    let target_mpidr = super::gic::cpu_affinity(cpu_id);

    // Context ID: pass cpu_id so the new CPU knows who it is
    let context_id = cpu_id as u64;

    let mut ret = PSCI_RETURN_NOT_ATTEMPTED;
    let mut attempts_made = 0usize;
    for attempt in 0..PSCI_CPU_ON_MAX_ATTEMPTS {
        attempts_made = attempt + 1;
        // Preserve the established conduit order on every bounded attempt:
        // HVC64 first, then HVC32. SMC remains deliberately excluded: an EL1
        // guest has no EL3 conduit, so SMC would trap to EL2 and may fault.
        // The 32-bit call has no room for Aff3 (PSCI, section 5.1.4), without which
        // it could start another CPU.
        let hvc64_ret = psci_cpu_on(target_mpidr, entry_phys, context_id);
        let hvc32_ret = if psci_cpu_on_was_accepted(hvc64_ret) || target_mpidr >> 32 != 0 {
            None
        } else {
            crate::serial_println!(
                "[smp] CPU {} attempt {}/{}: HVC64 failed (ret={}), trying HVC32...",
                cpu_id,
                attempt + 1,
                PSCI_CPU_ON_MAX_ATTEMPTS,
                hvc64_ret
            );
            Some(psci_cpu_on_32(target_mpidr, entry_phys, context_id))
        };
        ret = match hvc32_ret {
            None => hvc64_ret,
            Some(hvc32_ret) if psci_cpu_on_was_accepted(hvc32_ret) => hvc32_ret,
            Some(hvc32_ret) => psci_cpu_on_attempt_failure(hvc64_ret, hvc32_ret),
        };
        LAST_PSCI_RETURN_CODE[cpu_id].store(ret, Ordering::Release);

        if psci_cpu_on_was_accepted(ret) {
            if attempt > 0 {
                crate::serial_println!(
                    "[smp] CPU {}: PSCI CPU_ON accepted after {} attempts (raw_status={})",
                    cpu_id,
                    attempt + 1,
                    ret
                );
            }
            return PSCI_RETURN_SUCCESS;
        }
        if ret == PSCI_RETURN_ALREADY_ON && is_cpu_online(cpu_id) {
            crate::serial_println!(
                "[smp] CPU {}: PSCI claimed ALREADY_ON and the local online flag confirms it",
                cpu_id
            );
            return PSCI_RETURN_SUCCESS;
        }
        let attempt_retryable = psci_cpu_on_failure_is_transient(hvc64_ret)
            || hvc32_ret.is_some_and(psci_cpu_on_failure_is_transient);
        if !attempt_retryable || attempt + 1 == PSCI_CPU_ON_MAX_ATTEMPTS {
            break;
        }
        psci_cpu_on_retry_backoff();
    }

    if ret == PSCI_RETURN_ALREADY_ON && !is_cpu_online(cpu_id) {
        let stage = bringup_stage_of(cpu_id);
        crate::serial_println!(
            "[smp] PSCI claimed ALREADY_ON for CPU {}, but CPU is not online: bring-up stage={} {}",
            cpu_id,
            stage,
            bringup_stage_name(stage)
        );
    } else if ret != 0 {
        crate::serial_println!(
            "[smp] PSCI CPU_ON failed for CPU {} after {} attempts: ret={} (MPIDR={:#x} entry={:#x})",
            cpu_id,
            attempts_made,
            ret,
            target_mpidr,
            entry_phys
        );
    }

    ret
}

/// Last raw PSCI status observed for a CPU, retained for online-timeout diagnostics.
pub fn last_psci_return_code(cpu_id: usize) -> i64 {
    LAST_PSCI_RETURN_CODE
        .get(cpu_id)
        .map(|status| status.load(Ordering::Acquire))
        .unwrap_or(PSCI_RETURN_INVALID_PARAMS)
}

/// Return a readable name for a raw PSCI status code.
pub fn psci_return_code_name(status: i64) -> &'static str {
    match status {
        PSCI_RETURN_SUCCESS => "success",
        PSCI_RETURN_NOT_SUPPORTED => "not-supported",
        PSCI_RETURN_INVALID_PARAMS => "invalid-params",
        PSCI_RETURN_DENIED => "denied",
        PSCI_RETURN_ALREADY_ON => "already-on",
        PSCI_RETURN_ON_PENDING => "on-pending",
        PSCI_RETURN_INTERNAL_FAILURE => "internal-failure",
        PSCI_RETURN_NOT_PRESENT => "not-present",
        PSCI_RETURN_INVALID_ADDRESS => "invalid-address",
        PSCI_RETURN_NOT_ATTEMPTED => "not-attempted",
        _ => "unknown",
    }
}

/// Get the number of CPUs currently online.
pub fn cpus_online() -> u64 {
    CPUS_ONLINE.load(Ordering::Acquire)
}

/// Check if a specific CPU is online.
pub fn is_cpu_online(cpu_id: usize) -> bool {
    (cpu_id as u64) < cpus_online()
}

/// Wait until each CPU below `cpu_id` is online, which makes this one the next.
///
/// If one of them never comes, neither does this one: it sleeps here for good,
/// and CPU 0 reports it as offline at the stage before this. Work is placed on
/// CPUs 0 to `cpus_online()` - 1, so a CPU above a missing one could not be
/// given any, and with it in the count the missing one would be.
fn wait_to_join(cpu_id: usize) {
    while cpus_online() < cpu_id as u64 {
        // SAFETY: sleeps until an event. `join` sends one after it counts, and
        // one that comes between the test and this instruction ends it at once
        // (Arm ARM, "Wait for Event").
        unsafe { core::arch::asm!("wfe", options(nomem, nostack, preserves_flags)) };
    }
}

/// Count this CPU, whose turn it is, as online, and wake the one after it.
fn join() {
    CPUS_ONLINE.fetch_add(1, Ordering::Release);
    // SAFETY: a barrier, so that the count is seen before the event, and the event.
    unsafe { core::arch::asm!("dsb ish", "sev", options(nostack, preserves_flags)) };
}

/// Secondary CPU entry point.
///
/// Called from boot.S after PSCI CPU_ON starts the CPU and boot.S
/// sets up the stack, MMU, and exception vectors.
///
/// Initializes per-CPU data, GIC CPU interface, timer, and creates
/// this CPU's idle thread. After initialization, enters the idle loop
/// and participates in scheduling.
#[no_mangle]
pub extern "C" fn secondary_cpu_entry_rust(cpu_id: u64) -> ! {
    // Emit raw UART character to signal this CPU is alive
    crate::serial_line::Line::new().char(b'0' + cpu_id as u8);
    set_bringup_stage(cpu_id as usize, BRINGUP_STAGE_RUST_ENTRY);

    if !super::user_cpu::init() {
        log::warn!("[smp] CPU {} refused by the EL0 capability contract", cpu_id);
        loop {
            unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
        }
    }

    // Initialize per-CPU data (sets TPIDR_EL1 for this CPU)
    crate::per_cpu_aarch64::init_cpu(cpu_id as usize);
    set_bringup_stage(cpu_id as usize, BRINGUP_STAGE_PER_CPU_DATA_INITIALIZED);

    // Store the boot TTBR0 as the kernel page table for this CPU.
    let boot_ttbr0: u64;
    unsafe {
        core::arch::asm!("mrs {}, ttbr0_el1", out(reg) boot_ttbr0, options(nomem, nostack));
    }
    crate::per_cpu_aarch64::set_kernel_cr3(boot_ttbr0);
    super::cache::grant_el0_cache_maintenance();
    set_bringup_stage(cpu_id as usize, BRINGUP_STAGE_KERNEL_PAGE_TABLE_RECORDED);

    // Set kernel stack top for this CPU.
    // boot.S sets SP to SMP_STACK_BASE_PHYS + (cpu_id+1)*0x200000 (physical),
    // then adds KERNEL_VIRT_BASE after enabling MMU.
    // This value is critical: when a user thread runs on this CPU and an
    // exception occurs, the kernel needs to switch to this stack.
    let kernel_stack_top = super::constants::percpu_kernel_stack_top(cpu_id as usize);
    crate::per_cpu_aarch64::set_kernel_stack_top(kernel_stack_top);
    set_bringup_stage(cpu_id as usize, BRINGUP_STAGE_KERNEL_STACK_RECORDED);

    // The interrupt controller. A CPU that no interrupt reaches stops here, and
    // CPU 0 reports it as offline at this stage. Nothing knows of it yet but its
    // own per-CPU block: a thread queued on it would never run.
    set_bringup_stage(
        cpu_id as usize,
        BRINGUP_STAGE_ENTERING_GIC_CPU_INTERFACE_INIT,
    );
    if !super::gic::init_cpu_interface_secondary() {
        crate::serial_println!("[smp] CPU {} stays offline: no interrupt can reach it", cpu_id);
        loop {
            // SAFETY: waits, with interrupts masked.
            unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
        }
    }
    set_bringup_stage(cpu_id as usize, BRINGUP_STAGE_GIC_CPU_INTERFACE_INITIALIZED);
    wait_to_join(cpu_id as usize);

    // It can name itself, and will come online: publish its slab magazines
    // before it joins the scheduler (E1 plan, 5.4a).
    crate::memory::kmem::register_cpu();

    // Initialize timer for this CPU (arm virtual timer, enable PPI 27)
    set_bringup_stage(cpu_id as usize, BRINGUP_STAGE_ENTERING_TIMER_INIT);
    super::timer_interrupt::init_secondary();
    set_bringup_stage(cpu_id as usize, BRINGUP_STAGE_TIMER_INITIALIZED);

    // Create and register this CPU's idle thread with the scheduler.
    // This must happen before enabling interrupts — the scheduler needs
    // an idle thread for this CPU before timer interrupts fire.
    create_and_register_idle_thread(cpu_id as usize);

    // Publish every readiness signal before unmasking interrupts. The timer was
    // armed earlier, so its PPI may already be pending here. If that first IRQ
    // schedules another thread, the bootstrap continuation is intentionally not
    // saved because it is registered as this CPU's idle thread. Nothing after the
    // unmask is therefore guaranteed to run. This is the same bootstrap-handoff
    // invariant enforced for CPU 0's first userspace dispatch in main_aarch64.rs.
    set_bringup_stage(cpu_id as usize, BRINGUP_STAGE_INTERRUPT_HANDOFF_READY);
    set_bringup_stage(cpu_id as usize, BRINGUP_STAGE_ONLINE);
    join();

    // This CPU's AHCI completion poller, on a controller whose completions
    // raise no interrupt this kernel takes, starts as the CPU comes online and
    // before it dispatches (design §6; DEV-48(3)). It is queued on this CPU,
    // so the scheduler runs it once interrupts are unmasked.
    crate::drivers::ahci::start_completion_poller(cpu_id as usize);

    // This must be the final fallible control-flow handoff. A pending timer or
    // SGI may dispatch a runnable thread instead of returning here.
    unsafe {
        super::cpu::enable_interrupts();
    }

    // Idle loop — wait for interrupts, handle timer, participate in scheduling
    loop {
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
    }
}

/// Create an idle thread for a secondary CPU and register it with the scheduler.
fn create_and_register_idle_thread(cpu_id: usize) {
    use crate::memory::arch_stub::VirtAddr;
    use crate::task::thread::{Thread, ThreadPrivilege, ThreadState};

    set_bringup_stage(cpu_id, BRINGUP_STAGE_ALLOCATING_IDLE_THREAD);

    // Boot stack addresses — must match boot.S layout.
    let boot_stack_top = VirtAddr::new(super::constants::percpu_kernel_stack_top(cpu_id));
    let boot_stack_bottom = VirtAddr::new(super::constants::percpu_kernel_stack_bottom(cpu_id));
    let dummy_tls = VirtAddr::zero();

    // Secondary CPU bring-up runs before PID 1: a refusal stops the boot (plan 7.4).
    let name = crate::task::fallible::try_format(format_args!("idle/{}", cpu_id))
        .expect("boot: idle thread name");
    let idle = Thread::new(name, idle_thread_fn, boot_stack_top, boot_stack_bottom, dummy_tls, ThreadPrivilege::Kernel)
        .expect("boot: idle thread");
    let mut idle_task = alloc::boxed::Box::try_new(idle).expect("boot: idle thread box");
    set_bringup_stage(cpu_id, BRINGUP_STAGE_IDLE_THREAD_ALLOCATED);

    // CRITICAL: Set kernel_stack_top to this CPU's boot stack. Without this,
    // setup_idle_return_arm64 falls back to the per-CPU kernel_stack_top from
    // the last dispatched thread, causing the idle loop to run on that thread's
    // kernel stack and corrupt its SVC frame.
    idle_task.kernel_stack_top = Some(boot_stack_top);

    // Mark as running and already started (this CPU is already executing)
    idle_task.state = ThreadState::Running;
    idle_task.has_started = true;

    // Initialize context to idle_loop_arm64 at creation time to prevent
    // INSTRUCTION_ABORT at ELR=0x0 if dispatched before first timer save.
    idle_task.context.elr_el1 = super::context_switch::idle_loop_arm64 as *const () as u64;
    idle_task.context.spsr_el1 = 0x5; // EL1h, interrupts enabled

    // Set per-CPU current thread pointer
    let idle_task_ptr = &*idle_task as *const _ as *mut crate::task::thread::Thread;
    crate::per_cpu_aarch64::set_current_thread(idle_task_ptr);

    // Register with the global scheduler
    set_bringup_stage(cpu_id, BRINGUP_STAGE_REGISTERING_IDLE_THREAD);
    crate::task::scheduler::register_cpu_idle_thread(cpu_id, idle_task);
    set_bringup_stage(cpu_id, BRINGUP_STAGE_IDLE_THREAD_REGISTERED);
}

/// Idle thread function for secondary CPUs.
fn idle_thread_fn() {
    loop {
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
    }
}
