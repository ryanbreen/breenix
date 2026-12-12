"""Run boot.S's EL2-to-EL1 handoffs on QEMU and copy with FEAT_MOPS at EL1.

The user copies use FEAT_MOPS's CPY* instructions where the CPU reports them.
When EL2 is enabled, EL1 may execute them only if HCRX_EL2.MSCEn is 1, and a
Memory Copy exception taken from EL1 goes to EL1 only if HCRX_EL2.MCE2 is 0
(Arm ARM, HCRX_EL2). Breenix owns EL2 when it is entered there, so its handoff
must set both.

Each case lifts one handoff block (`drop_to_el1` for the boot CPU,
`secondary_drop_to_el1` for the others) out of boot.S unchanged and runs it on
QEMU's `virt` machine with `virtualization=on` and `-cpu max`, which starts at
EL2 and implements FEAT_HCX and FEAT_MOPS. The block returns to EL1, where the
case copies 64 bytes with CPYFP/CPYFM/CPYFE and checks them, then calls EL2,
which reads HCRX_EL2. The verdict leaves through semihosting's exit status.

Two more cases run each block under EL3 firmware that leaves SCR_EL3.HXEn
clear (`secure=on`): there an EL2 access to HCRX_EL2 traps to EL3, so the
handoff must reach EL1 without one.
"""

import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
BOOT = ROOT / "kernel/src/arch_impl/aarch64/boot.S"
QEMU = shutil.which("qemu-system-aarch64", path=os.environ.get("HOST_CHECKS_PATH"))
if QEMU and os.environ.get("HOST_CHECK_QEMU_PARENT"):
    QEMU = "qemu-system-aarch64"

# Exit statuses the image reports.
PASS = 0
COPY_WRONG = 2
MSCEN_CLEAR = 3
MCE2_SET = 4
EL1_EXCEPTION = 16  # plus the exception class taken at EL1
EL2_EXCEPTION = 80  # plus the exception class taken at EL2 that is not the HVC
UNEXPECTED_VECTOR = 99

IMAGE = r"""
    .arch armv8.8-a
    .text
    .global _start
_start:
    adr x0, el2_vectors
    msr vbar_el2, x0
    isb
    b {block}

{handoff}

{target}:
    adr x0, el1_vectors
    msr vbar_el1, x0
    isb
    adr x0, dst
    adr x1, src
    mov x2, #64
    cpyfp [x0]!, [x1]!, x2!
    cpyfm [x0]!, [x1]!, x2!
    cpyfe [x0]!, [x1]!, x2!
    adr x0, dst
    adr x1, src
    mov x2, #8
1:
    ldr x3, [x0], #8
    ldr x4, [x1], #8
    cmp x3, x4
    b.ne 2f
    subs x2, x2, #1
    b.ne 1b
    hvc #0
2:
    mov x1, #{copy_wrong}
    b exit

// Semihosting SYS_EXIT (0x18) with ADP_Stopped_ApplicationExit (0x20026) and
// the status in x1.
exit:
    adr x2, exit_block
    mov x3, #0x0026
    movk x3, #0x2, lsl #16
    stp x3, x1, [x2]
    mov x1, x2
    mov x0, #0x18
    hlt #0xf000
    b .

el1_sync:
    mrs x1, esr_el1
    lsr x1, x1, #26
    add x1, x1, #{el1_exception}
    b exit

el2_lower_sync:
    mrs x1, esr_el2
    lsr x1, x1, #26
    cmp x1, #0x16
    b.eq 3f
    add x1, x1, #{el2_exception}
    b exit
3:
    mrs x0, s3_4_c1_c2_2
    mov x1, #{mscen_clear}
    tbz x0, #11, exit
    mov x1, #{mce2_set}
    tbnz x0, #10, exit
    mov x1, #{passed}
    b exit

unexpected:
    mov x1, #{unexpected}
    b exit

    .balign 2048
el1_vectors:
{el1_entries}
    .balign 2048
el2_vectors:
{el2_entries}

    .data
    .balign 64
src:
    .byte {pattern}
    .balign 64
dst:
    .fill 64, 1, 0
    .balign 16
exit_block:
    .quad 0, 0
"""


def handoff(source, label):
    """boot.S's lines from `label:` through the block's first `eret`."""
    lines = source.split("\n")
    start = lines.index(f"{label}:")
    end = next(i for i in range(start, len(lines)) if re.match(r"\s*eret\b", lines[i]))
    return "\n".join(lines[start:end + 1])


def vectors(sync_at):
    """Sixteen 128-byte entries: `sync_at` goes to its handler, the rest are unexpected."""
    entries = []
    for i in range(16):
        handler = sync_at.get(i * 0x80, "unexpected")
        entries.append(f"    .balign 128\n    b {handler}")
    return "\n".join(entries)


def image(block, target):
    return IMAGE.format(
        block=block, handoff=handoff(BOOT.read_text(), block), target=target,
        copy_wrong=COPY_WRONG, el1_exception=EL1_EXCEPTION, el2_exception=EL2_EXCEPTION,
        mscen_clear=MSCEN_CLEAR, mce2_set=MCE2_SET, passed=PASS, unexpected=UNEXPECTED_VECTOR,
        # The handoff leaves EL1h, so an EL1 exception uses SP_ELx's synchronous entry.
        el1_entries=vectors({0x200: "el1_sync"}),
        # The HVC from EL1 is a lower-EL AArch64 synchronous exception.
        el2_entries=vectors({0x400: "el2_lower_sync"}),
        pattern=", ".join(str(1 + 3 * i) for i in range(64)))


# Firmware that owns EL3 and leaves SCR_EL3.HXEn clear: an EL2 access to
# HCRX_EL2 then traps to EL3 (Arm ARM, SCR_EL3.HXEn), which EL2 cannot catch or
# test for beforehand. The image starts at EL3 with SCR_EL3 = NS | RES1 [5:4] |
# HCE | RW and HXEn 0, enters the handoff at EL2h, and passes if the handoff
# reaches EL1 without trapping to EL3.
EL3_IMAGE = r"""
    .arch armv8.8-a
    .text
    .global _start
_start:
    adr x0, el3_vectors
    msr vbar_el3, x0
    adr x0, el2_vectors
    msr vbar_el2, x0
    mov x0, #((1 << 10) | (1 << 8) | (1 << 5) | (1 << 4) | 1)
    msr scr_el3, x0
    mov x0, #0x3c9
    msr spsr_el3, x0
    adr x0, {block}
    msr elr_el3, x0
    isb
    eret

{handoff}

{target}:
    mov x1, #{passed}
    b exit

exit:
    adr x2, exit_block
    mov x3, #0x0026
    movk x3, #0x2, lsl #16
    stp x3, x1, [x2]
    mov x1, x2
    mov x0, #0x18
    hlt #0xf000
    b .

el3_lower_sync:
    mrs x1, esr_el3
    lsr x1, x1, #26
    add x1, x1, #{el3_exception}
    b exit

unexpected:
    mov x1, #{unexpected}
    b exit

    .balign 2048
el2_vectors:
{el2_entries}
    .balign 2048
el3_vectors:
{el3_entries}

    .data
    .balign 16
exit_block:
    .quad 0, 0
"""
EL3_EXCEPTION = 144  # plus the exception class EL3 took from the handoff (0x18: system register trap)


def el3_image(block, target):
    return EL3_IMAGE.format(
        block=block, handoff=handoff(BOOT.read_text(), block), target=target,
        passed=PASS, unexpected=UNEXPECTED_VECTOR, el3_exception=EL3_EXCEPTION,
        el2_entries=vectors({}),
        # The handoff runs at EL2, a lower EL in AArch64, so a trap uses offset 0x400.
        el3_entries=vectors({0x400: "el3_lower_sync"}))


def rust_lld():
    sysroot = subprocess.run(["rustc", "--print", "sysroot"], capture_output=True, text=True,
                             check=True).stdout.strip()
    found = sorted(Path(sysroot, "lib", "rustlib").glob("*/bin/rust-lld"))
    return found[0] if found else None


@unittest.skipUnless(QEMU and shutil.which("clang") and shutil.which("rustc"),
                     "needs qemu-system-aarch64, clang and rustc's rust-lld")
class El2Handoff(unittest.TestCase):
    def run_handoff(self, block, target, el3=False):
        lld = rust_lld()
        self.assertIsNotNone(lld, "rustc's sysroot has no rust-lld")
        source = el3_image(block, target) if el3 else image(block, target)
        machine = "virt,virtualization=on,secure=on" if el3 else "virt,virtualization=on"
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            (root / "image.S").write_text(source)
            subprocess.run(["clang", "--target=aarch64-none-elf", "-c", "image.S", "-o", "image.o"],
                           cwd=root, check=True, timeout=60)
            subprocess.run([str(lld), "-flavor", "gnu", "-Ttext=0x40080000", "-e", "_start",
                            "-o", "image.elf", "image.o"], cwd=root, check=True, timeout=60)
            run = subprocess.run(
                [QEMU, "-M", machine, "-accel", "tcg", "-cpu", "max", "-m", "128M",
                 "-nodefaults", "-no-user-config", "-nic", "none",
                 "-display", "none", "-serial", "null", "-monitor", "none",
                 "-semihosting-config", "enable=on,target=native", "-kernel", "image.elf"],
                cwd=root, timeout=60, capture_output=True, text=True)
        status = run.returncode
        meaning = {
            COPY_WRONG: "the FEAT_MOPS copy at EL1 produced the wrong bytes",
            MSCEN_CLEAR: "HCRX_EL2.MSCEn is clear after the handoff",
            MCE2_SET: "HCRX_EL2.MCE2 is set after the handoff",
            UNEXPECTED_VECTOR: "an unexpected exception vector was taken",
        }.get(status)
        if meaning is None and EL1_EXCEPTION <= status < EL2_EXCEPTION:
            meaning = f"EL1 took exception class {status - EL1_EXCEPTION:#x} (0x0: undefined)"
        elif meaning is None and EL2_EXCEPTION <= status < EL3_EXCEPTION:
            meaning = f"EL2 took exception class {status - EL2_EXCEPTION:#x} instead of the HVC"
        elif meaning is None and status >= EL3_EXCEPTION:
            meaning = f"the handoff trapped to EL3 with exception class {status - EL3_EXCEPTION:#x}"
        self.assertEqual(status, PASS, f"{block}: {meaning or 'status'} ({status}); {run.stderr}")

    def test_boot_cpu_handoff_lets_el1_copy_with_mops(self):
        self.run_handoff("drop_to_el1", "el1_init")

    def test_secondary_cpu_handoff_lets_el1_copy_with_mops(self):
        self.run_handoff("secondary_drop_to_el1", "secondary_el1_init")

    def test_boot_cpu_handoff_reaches_el1_under_el3_without_hxen(self):
        self.run_handoff("drop_to_el1", "el1_init", el3=True)

    def test_secondary_cpu_handoff_reaches_el1_under_el3_without_hxen(self):
        self.run_handoff("secondary_drop_to_el1", "secondary_el1_init", el3=True)


if __name__ == "__main__":
    unittest.main()
