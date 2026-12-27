#!/usr/bin/env python3
"""Run the ARM64 interrupt controller's completion and bring-up on the host.

The functions are taken from kernel/src/arch_impl/aarch64/gic.rs and compiled as
they are, over recorded register accesses:

* GICv2 is given back the whole value that it gave, with the CPU that sent a
  software-generated interrupt in it (Arm IHI 0048B, 4.4.5).
* A secondary CPU's redistributor is awake before the CPU's interface is set up,
  and one that stays asleep, or is missing, is reported and not passed over.
* A CPU uses the redistributor that names it, wherever that is, and no other, by all
  four fields of its affinity.
* A software-generated interrupt names its target by all four fields too.
* A redistributor is known by its identification register. An address that reads as 0
  is none, wherever the firmware says that they are, and neither is the distributor,
  whose own identification register is at the same offset and reads the same.
* The distributor's affinity routing is never turned off, and is turned on only once
  each interrupt group is off, which the distributor reports by a bit of its own
  (Arm IHI 0069, "GICD_CTLR, Distributor Control Register"). One that never reports
  it is refused with the routing still off.
* The CPUs that are online are 0 to `cpus_online()` - 1 at every moment, in
  whatever order they start, and also when one of them fails (smp.rs).

The last check reads smp.rs: a CPU that no interrupt reaches is not published,
and nothing knows of one that still waits for the CPUs below it.
"""

from pathlib import Path
import platform
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
GIC = (ROOT / "kernel/src/arch_impl/aarch64/gic.rs").read_text(encoding="utf-8")
SMP = (ROOT / "kernel/src/arch_impl/aarch64/smp.rs").read_text(encoding="utf-8")


def block(source, head):
    """The item whose text starts with `head`, to its closing brace."""
    start = source.index(head)
    end = source.index("{", start)
    depth = 0
    while True:
        depth += (source[end] == "{") - (source[end] == "}")
        end += 1
        if depth == 0:
            return source[start:end]


ITEMS = "\n".join([
    "#[derive(Clone, Copy)]\npub struct Acknowledged(u32);",
    block(GIC, "impl Acknowledged {"),
    *(block(GIC, head) for head in (
        "pub fn acknowledge_irq(", "pub fn priority_drop_irq(", "pub fn deactivate_irq(", "fn write_gicv3_eoir(",
        "pub fn init_cpu_interface_secondary(", "fn init_gicv3_redistributor(", "fn typer_affinity(",
        "fn cpu_affinity(", "fn get_cpu_id_from_mpidr(", "fn sgi1r(", "fn gicr_rd_base_for_cpu(",
        "fn find_own_redistributor(", "fn probe_and_validate_gicr(", "fn init_gicv3_distributor(",
        "fn gicd_ctlr_enable_grp0(", "fn gicd_ctlr_enable_grp1_ns(", "fn gicd_ctlr_are_ns(", "fn gicd_ctlr_ds(")),
    *(block(GIC, head) for head in ("fn gicd_write_ctlr(",) if head in GIC),
    *re.findall(r"^static CPU_GROUP:[^;]*;", GIC, re.M),
    re.search(r"^static GICR_RD_BASES:.*?\];$", GIC, re.M | re.S).group(),
    *re.findall(r"^(?:pub )?const (?:GICC_IAR|GICC_EOIR|GICC_PMR|GICC_BPR|GICC_CTLR|MAX_VALID_IRQ|MPIDR_AFF0|GICR_WAKER\w*|GICR_WAKE_READS|"
                r"GICR_TYPER\w*|GICR_PIDR2|GICD_CTLR\w*|GICD_TYPER|GICD_ICENABLER|GICD_ICPENDR|GICD_IGROUPR|GICD_IPRIORITYR|GICR_FRAME_SIZE|GICR_SGI_OFFSET|GICR_IGROUPR0|GICR_ISENABLER0|GICR_ICENABLER0|GICR_IPRIORITYR0):[^;]*;", GIC, re.M),
])
JOIN = "\n".join([
    *re.findall(r"^static CPUS_ONLINE:[^;]*;", SMP, re.M),
    *(block(SMP, head) for head in (
        "pub fn cpus_online(", "pub fn is_cpu_online(", "fn wait_to_join(", "fn join(")),
])

HARNESS = r"""
#![allow(dead_code)]
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

macro_rules! serial_println { ($($arg:tt)*) => { let _ = format!($($arg)*); }; }
pub(crate) use serial_println;
mod tracing { pub mod providers { pub mod counters { pub fn count_gic_spi55_ack() {} } } }
mod constants {
    pub const SGI_RESCHEDULE: u32 = 0;
    pub const SGI_TIMER_REARM: u32 = 1;
    pub const SGI_WAKE: u32 = 2;
    pub const SGI_SLAB_DRAIN: u32 = 3;
}
mod platform_config {
    use super::*;
    pub static SIZE: AtomicUsize = AtomicUsize::new(0);
    pub static BASE: AtomicU64 = AtomicU64::new(0x080A_0000);
    pub fn gicr_base_phys() -> u64 { BASE.load(Ordering::Relaxed) }
    pub fn set_gicr_base_phys(base: u64) { BASE.store(base, Ordering::Relaxed); }
    pub fn gicd_base_phys() -> u64 { 0x0800_0000 }
    pub fn is_qemu() -> bool { true }
    pub fn gicr_size() -> u64 { SIZE.load(Ordering::Relaxed) as u64 }
}

mod smp {
    use super::*;
__JOIN__

    /// Each CPU starts on a thread of its own, the last one first. `failed` ends
    /// before its turn, as a CPU that no interrupt reaches does.
    fn start(failed: Option<usize>) {
        CPUS_ONLINE.store(1, Ordering::Relaxed);
        let last = failed.map_or(7, |cpu| cpu - 1);
        for cpu in (1..8).rev().filter(|&cpu| Some(cpu) != failed) {
            std::thread::spawn(move || {
                wait_to_join(cpu);
                assert!(cpu <= last, "CPU {cpu} came online above one that failed");
                assert_eq!(cpus_online(), cpu as u64, "another CPU has this one's turn");
                join();
                assert!(is_cpu_online(cpu));
            });
            // Late enough to show one that does not wait.
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let limit = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while cpus_online() <= last as u64 {
            assert!(std::time::Instant::now() < limit, "{} CPUs are online", cpus_online());
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(cpus_online(), last as u64 + 1);
        assert_eq!((0..8).filter(|&cpu| is_cpu_online(cpu)).collect::<Vec<_>>(), (0..=last).collect::<Vec<_>>());
    }

    #[test]
    fn the_cpus_come_online_in_order() {
        start(None);
        // The CPUs above a failed one wait for good, so this is last.
        start(Some(2));
    }
}

mod gic {
    use super::*;
    const GICR_RDIST_SLOTS: usize = 8;
    static ACTIVE_GIC_VERSION: AtomicU8 = AtomicU8::new(0);
    static USE_GROUP0: AtomicBool = AtomicBool::new(false);
    static DS_ENABLED: AtomicBool = AtomicBool::new(false);
    static EFFECTIVE_SPLIT_EOI: AtomicBool = AtomicBool::new(false);
    static LAST_ACK_GROUP: AtomicU32 = AtomicU32::new(1);
    static GICR_VALID: AtomicBool = AtomicBool::new(true);
    static GICR_PROBED: AtomicBool = AtomicBool::new(false);
    const RD_BASE: usize = 0x080A_0000;

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Did { Asked(u32), Awake, Interface, Enabled, Gicc(usize, u32) }

    thread_local! {
        static LOG: RefCell<Vec<Did>> = const { RefCell::new(Vec::new()) };
        static IAR: Cell<u32> = const { Cell::new(0) };
        static WAKER: Cell<u32> = const { Cell::new(0) };
        /// Reads until the redistributor wakes.
        static SLEEPS: Cell<u32> = const { Cell::new(0) };
        /// The affinity of the CPU under test, as MPIDR_EL1 has it.
        static CPU: Cell<u64> = const { Cell::new(1) };
        /// The affinity in each redistributor, in the order that they have in
        /// memory, and the place of the one that the CPU under test may touch.
        static ORDER: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
        static OWN: Cell<usize> = const { Cell::new(0) };
    }
    fn own_base() -> usize { RD_BASE + OWN.get() * GICR_FRAME_SIZE }
    /// The redistributors are in this order now, and none is found yet.
    fn redistributors(order: &[u32], size: usize) {
        ORDER.with(|now| *now.borrow_mut() = order.to_vec());
        platform_config::SIZE.store(size, Ordering::Relaxed);
        GICR_RD_BASES.iter().for_each(|base| base.store(0, Ordering::Relaxed));
    }
    fn asleep(reads: u32) {
        WAKER.set(GICR_WAKER_PROCESSOR_SLEEP | GICR_WAKER_CHILDREN_ASLEEP);
        SLEEPS.set(reads);
    }
    fn log(did: Did) { LOG.with(|log| log.borrow_mut().push(did)); }
    fn logged() -> Vec<Did> { LOG.with(|log| log.take()) }

    fn gicc_read(offset: usize) -> u32 { assert_eq!(offset, GICC_IAR); IAR.get() }
    fn gicc_write(offset: usize, value: u32) { log(Did::Gicc(offset, value)); }
    /// One address space: nothing answers at the first base, which reads as 0, the
    /// distributor is at the second, a redistributor whose GICR_WAKER is 0 is at
    /// RD_BASE, and the rest faults.
    fn probe_mmio_u32(address: usize) -> Option<u32> {
        match address {
            0x0700_0000..=0x0701_FFFF => Some(0),
            0x0800_FFE8 => Some(0x3B),
            _ if address == RD_BASE + 0xFFE8 => Some(0x3B),
            _ if (RD_BASE..RD_BASE + GICR_FRAME_SIZE).contains(&address) => Some(0),
            _ => None,
        }
    }

    const GROUPS: u32 = 0b11;
    const ROUTING: u32 = 1 << 4;
    const PENDING: u32 = 1 << 31;
    thread_local! {
        static CTLR: Cell<u32> = const { Cell::new(0) };
        /// Reads of GICD_CTLR until the groups that were turned off are off.
        static TURNING_OFF: Cell<u32> = const { Cell::new(0) };
        /// How many reads that takes.
        static SLOW: Cell<u32> = const { Cell::new(5) };
    }
    fn gicd_read(offset: usize) -> u32 {
        match offset {
            GICD_CTLR => {
                let left = TURNING_OFF.get();
                TURNING_OFF.set(left.saturating_sub(1));
                CTLR.get() | if left != 0 { PENDING } else { 0 }
            }
            // 64 interrupts.
            GICD_TYPER => 1,
            _ => panic!("read of {offset:#x}"),
        }
    }
    fn gicd_write(offset: usize, value: u32) {
        if offset != GICD_CTLR { return; }
        let old = CTLR.get();
        let on = old & GROUPS != 0 || TURNING_OFF.get() != 0;
        assert!(old & ROUTING == 0 || value & ROUTING != 0, "affinity routing is turned off");
        assert!(old & ROUTING != 0 || value & ROUTING == 0 || !on, "affinity routing is turned on while a group is on");
        if old & !value & GROUPS != 0 { TURNING_OFF.set(SLOW.get()); }
        CTLR.set(value & !PENDING);
    }
    fn initial_priority_mask() -> u8 { 0xF8 }
    fn default_irq_priority() -> u8 { 0xA0 }
    fn own_affinity() -> u64 { CPU.get() }
    fn init_gicv3_cpu_interface(boot_cpu: bool) { assert!(!boot_cpu); log(Did::Interface); }
    fn gicr_typer(base: usize) -> u64 {
        let place = (base - RD_BASE) / GICR_FRAME_SIZE;
        ORDER.with(|order| {
            let order = order.borrow();
            assert!(place < order.len(), "read past the last redistributor");
            (order[place] as u64) << 32 | if place + 1 == order.len() { GICR_TYPER_LAST } else { 0 }
        })
    }
    fn gicr_read_at_rd_base(base: usize, offset: usize) -> u32 {
        if (base, offset) == (own_base() + GICR_SGI_OFFSET, GICR_IGROUPR0) {
            return u32::MAX;
        }
        assert_eq!((base, offset), (own_base(), GICR_WAKER), "another CPU's redistributor");
        if WAKER.get() & GICR_WAKER_PROCESSOR_SLEEP == 0 {
            if SLEEPS.get() == 0 {
                if WAKER.get() != 0 { WAKER.set(0); log(Did::Awake); }
            } else {
                SLEEPS.set(SLEEPS.get() - 1);
            }
        }
        WAKER.get()
    }
    fn gicr_write_at_rd_base(base: usize, offset: usize, value: u32) {
        if (base, offset) == (own_base(), GICR_WAKER) {
            WAKER.set(value);
            log(Did::Asked(value));
            return;
        }
        assert_eq!(base, own_base() + GICR_SGI_OFFSET, "another CPU's redistributor");
        if offset == GICR_ISENABLER0 {
            log(Did::Enabled);
        }
    }

__ITEMS__

    #[test]
    fn version_2_gets_the_sender_back() {
        ACTIVE_GIC_VERSION.store(2, Ordering::Relaxed);
        // SGI 0 from CPU 1, SGI 3 from CPU 7, SGI 0 from CPU 0, and a device.
        for (value, irq) in [(0x400, 0), (7 << 10 | 3, 3), (0, 0), (33, 33)] {
            IAR.set(value);
            let taken = acknowledge_irq().expect("an interrupt");
            assert_eq!(taken.irq(), irq);
            priority_drop_irq(taken);
            assert_eq!(logged(), []);
            deactivate_irq(taken);
            assert_eq!(logged(), [Did::Gicc(GICC_EOIR, value)]);
        }
        IAR.set(1023);
        assert!(acknowledge_irq().is_none());

        // The versions share one static, so version 3 follows here.
        ACTIVE_GIC_VERSION.store(3, Ordering::Relaxed);
        let whole = [Did::Asked(GICR_WAKER_CHILDREN_ASLEEP), Did::Awake, Did::Enabled, Did::Interface];
        redistributors(&[0, 1, 2, 3], 0);
        OWN.set(1);
        asleep(3);
        assert!(init_cpu_interface_secondary());
        assert_eq!(logged(), whole);

        // It never wakes: nothing is enabled, and the caller hears of it.
        asleep(u32::MAX);
        assert!(!init_cpu_interface_secondary());
        assert_eq!(logged(), [Did::Asked(GICR_WAKER_CHILDREN_ASLEEP)]);

        // Out of order, each CPU wakes the one that names it.
        redistributors(&[2, 0, 3, 1], 4 * GICR_FRAME_SIZE);
        for (cpu, place) in [(1, 3), (2, 0), (3, 2)] {
            CPU.set(cpu);
            OWN.set(place);
            asleep(3);
            assert!(init_cpu_interface_secondary());
            assert_eq!(logged(), whole);
        }

        // None names CPU 1: it touches none, the one in its place least of all.
        redistributors(&[0, 2, 3], 4 * GICR_FRAME_SIZE);
        CPU.set(1);
        OWN.set(usize::MAX >> 20);
        asleep(3);
        assert!(!init_cpu_interface_secondary());
        assert_eq!(logged(), []);

        // Behind more redistributors than Breenix has CPUs, in a region that
        // tells its size.
        redistributors(&[0, 9, 8, 7, 6, 5, 4, 3, 2, 1], 10 * GICR_FRAME_SIZE);
        OWN.set(9);
        asleep(3);
        assert!(init_cpu_interface_secondary());
        assert_eq!(logged(), whole);

        // CPUs whose Aff3 to Aff1 are not 0, among others with the same Aff0. The
        // boot CPU is one of them: its number is 0 and its affinity is not.
        redistributors(&[0, 1, 0x0403_0200, 0x0403_0201], 4 * GICR_FRAME_SIZE);
        CPU.set(0x04_0003_0200);
        OWN.set(2);
        asleep(3);
        assert!(init_gicv3_redistributor(0));
        assert_eq!(logged(), whole[..3]);
        CPU.set(0x04_0003_0201);
        OWN.set(3);
        asleep(3);
        assert!(init_cpu_interface_secondary());
        assert_eq!(logged(), whole);
        assert_eq!(gicr_rd_base_for_cpu(1), Some(own_base()));

        // The firmware names a place where nothing answers, or the distributor's.
        for reported in [0x0700_0000, platform_config::gicd_base_phys()] {
            platform_config::BASE.store(reported, Ordering::Relaxed);
            GICR_VALID.store(false, Ordering::Relaxed);
            GICR_PROBED.store(false, Ordering::Relaxed);
            assert!(probe_and_validate_gicr());
            assert_eq!(platform_config::gicr_base_phys(), RD_BASE as u64);
        }
    }

    #[test]
    fn affinity_routing_changes_only_with_the_groups_off() {
        for left_by_firmware in [0, GROUPS, ROUTING, ROUTING | GROUPS] {
            CTLR.set(left_by_firmware);
            assert!(init_gicv3_distributor());
            assert_eq!(CTLR.get() & (ROUTING | GROUPS), ROUTING | GROUPS);
        }
        // The groups never go off: gicd_write refuses the routing.
        SLOW.set(u32::MAX);
        CTLR.set(GROUPS);
        assert!(!init_gicv3_distributor());
        assert_eq!(CTLR.get(), 0);
    }

    #[test]
    fn a_cpu_is_named_by_its_whole_affinity() {
        assert_eq!(cpu_affinity(3), 3);
        assert_eq!(sgi1r(2, cpu_affinity(3)), 2 << 24 | 1 << 3);
        CPU_GROUP.store(0x04_0003_0200, Ordering::Relaxed);
        assert_eq!(cpu_affinity(3), 0x04_0003_0203);
        assert_eq!(sgi1r(2, cpu_affinity(3)), 4 << 48 | 3 << 32 | 2 << 24 | 2 << 16 | 1 << 3);
    }
}
"""


def check_secondary_start():
    entry = block(SMP, 'pub extern "C" fn secondary_cpu_entry_rust(')
    refusal = entry.index("if !super::gic::init_cpu_interface_secondary() {")
    stops = block(entry[refusal:], "if !")
    assert "loop {" in stops and '"wfi"' in stops and "break" not in stops, "a refused CPU must stop"
    turn = entry.index("wait_to_join(cpu_id as usize);")
    assert turn > refusal + len(stops), "a CPU waits for its turn before it knows that it can join"
    for later in ("kmem::register_cpu()", "timer_interrupt::init_secondary()", "create_and_register_idle_thread(",
                  "join();"):
        assert entry.index(later) > turn, f"{later} comes before the CPU's turn"
    assert SMP.count("CPUS_ONLINE.fetch_add(") == 1 and "CPUS_ONLINE.store(" not in SMP, "join() alone counts a CPU"


def check_boot_group():
    init = block(GIC, "    fn init() {")
    assert init.index("CPU_GROUP.store(own_affinity() & !MPIDR_AFF0") < init.index("match version {"), \
        "the group is set after its first use"
    assert "let target_mpidr = super::gic::cpu_affinity(cpu_id);" in block(SMP, "pub fn release_cpu("), \
        "a CPU is started by another name than its affinity"


def main():
    check_secondary_start()
    check_boot_group()
    host = "apple-darwin" if platform.system() == "Darwin" else "unknown-linux-gnu"
    with tempfile.TemporaryDirectory(prefix="gic-completion-") as directory:
        source, binary = Path(directory) / "check.rs", Path(directory) / "check"
        source.write_text(HARNESS.replace("__ITEMS__", ITEMS).replace("__JOIN__", JOIN), encoding="utf-8")
        # The functions hold ARM64 instructions, so the check is an ARM64 program.
        subprocess.run(["rustc", "--edition=2021", "--test", "--target", f"aarch64-{host}", "-Aunexpected_cfgs",
                        str(source), "-o", str(binary)], check=True)
        subprocess.run([str(binary)], check=True)
    print("ARM64 GIC completion and bring-up passed")


if __name__ == "__main__":
    main()
