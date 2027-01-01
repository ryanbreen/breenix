#!/usr/bin/env python3
"""What a program meets when it uses an instruction that the ARM64 kernel leaves off.

The last arm of `handle_sync_exception` (exception.rs) and the feature list of
/proc/cpuinfo (cpuinfo.rs) are compiled as they are, on the host:

* An exception from user mode ends in a signal, whatever its class. SVE and SME have
  classes of their own, and later CPUs add more (Arm ARM, "ESR_EL1, EC").
* /proc/cpuinfo does not name SVE on a CPU that has it, since the kernel leaves it off.
"""

from pathlib import Path
import platform
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
ARM = ROOT / "kernel/src/arch_impl/aarch64"
EXCEPTION = (ARM / "exception.rs").read_text(encoding="utf-8")
CPUINFO = (ARM / "cpuinfo.rs").read_text(encoding="utf-8")


def block(source, head, after=0):
    """The item whose text starts with `head`, to its closing brace."""
    start = source.index(head, after)
    end = source.index("{", start)
    depth = 0
    while True:
        depth += (source[end] == "{") - (source[end] == "}")
        end += 1
        if depth == 0:
            return source[start:end]


HARNESS = r"""
#![allow(dead_code)]
use std::cell::Cell;
use std::fmt;

mod signal {
    #[path = "@ROOT@/kernel/src/signal/constants.rs"]
    pub mod constants;
    pub mod types {
        pub struct SigInfo { pub code: i32, pub address: u64 }
        impl SigInfo {
            pub fn fault(code: i32, address: u64) -> Self { Self { code, address } }
            pub fn from_trap(self, _: u64, _: u64) -> Self { self }
        }
    }
}
use signal::{constants::*, types::SigInfo};

struct Frame { spsr: u64, elr: u64 }
thread_local! { static TAKEN: Cell<Option<(u32, i32, u64)>> = const { Cell::new(None) }; }
fn take_el0_fault_signal(_: &mut Frame, sig: u32, info: SigInfo) {
    TAKEN.set(Some((sig, info.code, info.address)));
}
fn handle_unhandled_el1_exception(_: &Frame, ec: u32, _: u64, _: u64) -> ! { panic!("fatal: class {ec:#x}") }

__CLASSES__

fn last_arm(frame: *mut Frame, esr: u64, far: u64) {
    let ec = ((esr >> 26) & 0x3F) as u32;
    let iss = (esr & 0x1FFFFFF) as u32;
    match ec {
        __ARM__
    }
}

#[test]
fn a_program_gets_a_signal_for_each_class() {
    for ec in 0..64u64 {
        TAKEN.set(None);
        last_arm(&mut Frame { spsr: 0, elr: 0x4000 }, ec << 26, 0);
        let expected = if ec == 0x2c { (SIGFPE, FPE_FLTINV, 0x4000) } else { (SIGILL, ILL_ILLOPC, 0x4000) };
        assert_eq!(TAKEN.get(), Some(expected), "class {ec:#x}");
    }
}

#[test]
#[should_panic(expected = "fatal: class 0x19")]
fn the_kernel_does_not() {
    last_arm(&mut Frame { spsr: 5, elr: 0x4000 }, 0x19 << 26, 0);
}

__CPUINFO__

#[test]
fn sve_is_not_offered() {
    // ID_AA64PFR0_EL1: SVE, floating point, and Advanced SIMD with half precision.
    let cpu = CpuInfo { midr: 0, mpidr: 0, isar0: 0, isar1: 0, pfr0: 1 << 32 | 1 << 20 | 1 << 16, mmfr0: 0, clidr: 0 };
    assert_eq!(cpu.features().to_string(), "fp asimd");
}
"""


def main():
    arm = block(EXCEPTION, "        _ => {\n", EXCEPTION.index("frame_ref.elr = resume;"))
    program = HARNESS.replace("@ROOT@", str(ROOT)).replace("__ARM__", arm).replace(
        "__CLASSES__", block(EXCEPTION, "mod exception_class {")).replace(
        "__CPUINFO__", block(CPUINFO, "pub struct CpuInfo {") + "\n" + block(CPUINFO, "impl CpuInfo {"))
    host = "apple-darwin" if platform.system() == "Darwin" else "unknown-linux-gnu"
    with tempfile.TemporaryDirectory(prefix="user-instruction-") as directory:
        check, binary = Path(directory) / "check.rs", Path(directory) / "check"
        check.write_text(program, encoding="utf-8")
        # cpuinfo.rs holds ARM64 instructions, so the check is an ARM64 program.
        subprocess.run(["rustc", "--edition=2021", "--test", "--target", f"aarch64-{host}", str(check), "-o", str(binary)],
                       check=True)
        subprocess.run([str(binary)], check=True)
    print("ARM64 user instructions passed")


if __name__ == "__main__":
    main()
