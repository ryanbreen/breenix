#!/usr/bin/env python3
"""Run the ARM64 interrupt controller's completion and bring-up on the host.

The functions are taken from kernel/src/arch_impl/aarch64/gic.rs and compiled as
they are, over recorded register accesses:

* GICv2 is given back the whole value that it gave, with the CPU that sent a
  software-generated interrupt in it (Arm IHI 0048B, 4.4.5).
* A secondary CPU's redistributor is awake before the CPU's interface is set up,
  and one that stays asleep, or is missing, is reported and not passed over.

The last check reads smp.rs: a CPU that no interrupt reaches is not published.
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
        "pub fn init_cpu_interface_secondary(", "fn init_gicv3_redistributor(")),
    *re.findall(r"^(?:pub )?const (?:GICC_IAR|GICC_EOIR|GICC_PMR|GICC_BPR|GICC_CTLR|MAX_VALID_IRQ|GICR_WAKER\w*|GICR_WAKE_READS|"
                r"GICR_SGI_OFFSET|GICR_IGROUPR0|GICR_ISENABLER0|GICR_ICENABLER0|GICR_IPRIORITYR0):[^;]*;", GIC, re.M),
])

HARNESS = r"""
#![allow(dead_code)]
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

macro_rules! serial_println { ($($arg:tt)*) => { let _ = format!($($arg)*); }; }
pub(crate) use serial_println;
mod tracing { pub mod providers { pub mod counters { pub fn count_gic_spi55_ack() {} } } }
mod constants {
    pub const SGI_RESCHEDULE: u32 = 0;
    pub const SGI_TIMER_REARM: u32 = 1;
    pub const SGI_WAKE: u32 = 2;
    pub const SGI_SLAB_DRAIN: u32 = 3;
}

mod gic {
    use super::*;
    static ACTIVE_GIC_VERSION: AtomicU8 = AtomicU8::new(0);
    static USE_GROUP0: AtomicBool = AtomicBool::new(false);
    static DS_ENABLED: AtomicBool = AtomicBool::new(false);
    static EFFECTIVE_SPLIT_EOI: AtomicBool = AtomicBool::new(false);
    static LAST_ACK_GROUP: AtomicU32 = AtomicU32::new(1);
    static GICR_VALID: AtomicBool = AtomicBool::new(true);
    const RD_BASE: usize = 0x080A_0000;

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Did { Asked(u32), Awake, Interface, Enabled, Gicc(usize, u32) }

    thread_local! {
        static LOG: RefCell<Vec<Did>> = const { RefCell::new(Vec::new()) };
        static IAR: Cell<u32> = const { Cell::new(0) };
        static WAKER: Cell<u32> = const { Cell::new(0) };
        /// Reads until the redistributor wakes.
        static SLEEPS: Cell<u32> = const { Cell::new(0) };
        static HAS_ONE: Cell<bool> = const { Cell::new(true) };
    }
    fn log(did: Did) { LOG.with(|log| log.borrow_mut().push(did)); }
    fn logged() -> Vec<Did> { LOG.with(|log| log.take()) }

    fn gicc_read(offset: usize) -> u32 { assert_eq!(offset, GICC_IAR); IAR.get() }
    fn gicc_write(offset: usize, value: u32) { log(Did::Gicc(offset, value)); }
    fn initial_priority_mask() -> u8 { 0xF8 }
    fn default_irq_priority() -> u8 { 0xA0 }
    fn get_cpu_id_from_mpidr() -> usize { 1 }
    fn validate_gicr_range_for_cpu(_cpu: usize) -> bool { true }
    fn init_gicv3_cpu_interface(boot_cpu: bool) { assert!(!boot_cpu); log(Did::Interface); }
    fn gicr_init_rd_base_for_cpu(_cpu: usize) -> Option<usize> { HAS_ONE.get().then_some(RD_BASE) }
    fn gicr_read_at_rd_base(base: usize, offset: usize) -> u32 {
        assert_eq!((base, offset), (RD_BASE, GICR_WAKER));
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
        if (base, offset) == (RD_BASE, GICR_WAKER) {
            WAKER.set(value);
            log(Did::Asked(value));
        } else if (base, offset) == (RD_BASE + GICR_SGI_OFFSET, GICR_ISENABLER0) {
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
        WAKER.set(GICR_WAKER_PROCESSOR_SLEEP | GICR_WAKER_CHILDREN_ASLEEP);
        SLEEPS.set(3);
        assert!(init_cpu_interface_secondary());
        assert_eq!(logged(), [Did::Asked(GICR_WAKER_CHILDREN_ASLEEP), Did::Awake, Did::Enabled, Did::Interface]);

        // It never wakes: nothing is enabled, and the caller hears of it.
        WAKER.set(GICR_WAKER_PROCESSOR_SLEEP | GICR_WAKER_CHILDREN_ASLEEP);
        SLEEPS.set(u32::MAX);
        assert!(!init_cpu_interface_secondary());
        assert_eq!(logged(), [Did::Asked(GICR_WAKER_CHILDREN_ASLEEP)]);

        HAS_ONE.set(false);
        assert!(!init_cpu_interface_secondary());
        assert_eq!(logged(), []);
    }
}
"""


def check_secondary_start():
    entry = block(SMP, 'pub extern "C" fn secondary_cpu_entry_rust(')
    refusal = entry.index("if !super::gic::init_cpu_interface_secondary() {")
    stops = block(entry[refusal:], "if !")
    assert "loop {" in stops and '"wfi"' in stops and "break" not in stops, "a refused CPU must stop"
    for later in ("kmem::register_cpu()", "timer_interrupt::init_secondary()", "create_and_register_idle_thread(",
                  "CPU_ONLINE[cpu_id as usize].store(true", "CPUS_ONLINE.fetch_add("):
        assert entry.index(later) > refusal + len(stops), f"{later} comes before the refusal"


def main():
    check_secondary_start()
    host = "apple-darwin" if platform.system() == "Darwin" else "unknown-linux-gnu"
    with tempfile.TemporaryDirectory(prefix="gic-completion-") as directory:
        source, binary = Path(directory) / "check.rs", Path(directory) / "check"
        source.write_text(HARNESS.replace("__ITEMS__", ITEMS), encoding="utf-8")
        # The functions hold ARM64 instructions, so the check is an ARM64 program.
        subprocess.run(["rustc", "--edition=2021", "--test", "--target", f"aarch64-{host}", "-Aunexpected_cfgs",
                        str(source), "-o", str(binary)], check=True)
        subprocess.run([str(binary)], check=True)
    print("ARM64 GIC completion and bring-up passed")


if __name__ == "__main__":
    main()
