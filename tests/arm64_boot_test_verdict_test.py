#!/usr/bin/env python3
"""scripts/run-arm64-boot-test.sh keeps a BOOT_TESTS kernel's own verdict.

A kernel built with `--features boot_tests` prints `[BOOT_TESTS:PASS]` or a
`[BOOT_TESTS:FAIL...]` line, including `[BOOT_TESTS:FAIL:SELECTION]` for a
selection that names no test (ruling DEV-104(3)). A targeted run reads its
result from the script's exit status, so a `BOOT_TESTS=1` run must exit 0
only on the kernel's pass, whatever mode it was started in. `quick` used to
exit 0 as soon as the boot greeting appeared (#3377 review).

This drives the production script, copied verbatim with the host-lock library
and the accelerator wrapper into a scratch tree. Only the build, QEMU, the
host-slot supervisor and the QoS launcher are stand-ins: `cargo` writes an
empty kernel file, and `qemu-system-aarch64` writes a fixture serial log to the
`-serial file:` path the script passes it (a `@@PAUSE@@` line holds the rest
back for 4 s, longer than the script's grace after the greeting), then waits to
be stopped. The lock
is a scratch path, so the test never takes the host-wide QEMU lock.

Run: python3 tests/arm64_boot_test_verdict_test.py
"""
from pathlib import Path
import os
import shutil
import stat
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
COPIED = ("scripts/run-arm64-boot-test.sh", "scripts/qemu-arm64.py",
          "docker/qemu/lib/qemu-host-lock.sh")

STUBS = {
    "scripts/host-slots.sh": """
host_slots_start() { :; }
host_slot_acquire() { :; }
host_slot_release() { :; }
""",
    "scripts/qemu-ui-launch.sh": """#!/bin/bash
exec "$@"
""",
    "bin/cargo": """#!/bin/bash
mkdir -p target/aarch64-breenix-kernel/release
: > target/aarch64-breenix-kernel/release/kernel-aarch64
""",
    "bin/qemu-system-aarch64": """#!/bin/bash
for arg in "$@"; do
    case "$arg" in file:*) out="${arg#file:}" ;; esac
done
: > "$out"
while IFS= read -r line; do
    if [ "$line" = "@@PAUSE@@" ]; then sleep 4; else printf '%s\\n' "$line" >> "$out"; fi
done < "$FIXTURE_SERIAL"
exec sleep 60
""",
}

GREETING = "Breenix ARM64 Kernel Starting\nHello from ARM64!\n"

PASSING_POST = """========================================
Current exception level: EL1
MMU already enabled
Initializing memory management
Memory management ready
Initializing Generic Timer
Timer frequency: 62500000
[boot] Initializing GIC...
[boot] GIC initialized (version 2)
Enabling UART interrupts
Enabling GIC IRQ 33
Enabling interrupts
Interrupts enabled:
Initializing device drivers
Initializing network stack
Initializing filesystem
Initializing per-CPU data
Initializing process manager
Initializing scheduler
Initializing timer interrupt
Timer interrupt initialized
Breenix ARM64 Boot Complete
[BOOT_TESTS:PASS]
""" + GREETING


def tree(scratch):
    for name in COPIED:
        target = scratch / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / name, target)
    for name, text in STUBS.items():
        target = scratch / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)
        target.chmod(target.stat().st_mode | stat.S_IXUSR)


def run(scratch, serial, mode, boot_tests):
    fixture = scratch / "fixture.txt"
    fixture.write_text(serial)
    gate = scratch / "gate"
    gate.mkdir(exist_ok=True)
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(("BREENIX_", "BOOT_TESTS"))}
    env.update(PATH=f"{scratch / 'bin'}:{env['PATH']}", FIXTURE_SERIAL=str(fixture),
               BREENIX_GATE_TMP=str(gate), BREENIX_QEMU_LOCK=str(scratch / "a64.lock"),
               BREENIX_ARM64_BOOT_TEST_TIMEOUT="8")
    if boot_tests:
        env["BOOT_TESTS"] = "1"
    result = subprocess.run(["bash", str(scratch / "scripts/run-arm64-boot-test.sh"), mode],
                            cwd=scratch, env=env, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, text=True, timeout=60)
    return result.returncode, result.stdout


CASES = [
    # (name, serial, mode, BOOT_TESTS, expect exit 0)
    ("a failing verdict beside the greeting fails quick",
     "[BOOT_TESTS:START]\n[TESTS_COMPLETE:1/1:FAILED:1]\n[BOOT_TESTS:FAIL:1]\n" + GREETING,
     "quick", True, False),
    ("an unmatched selection beside the greeting fails quick",
     "[BOOT_TESTS:START]\n[BOOT_TESTS:SELECTION:pairing_tset]\n"
     "[BOOT_TESTS:SELECTION_UNMATCHED:pairing_tset]\n[BOOT_TESTS:FAIL:SELECTION]\n" + GREETING,
     "quick", True, False),
    ("a greeting with no verdict fails quick",
     "[BOOT_TESTS:START]\n" + GREETING, "quick", True, False),
    ("a passing verdict and the greeting pass quick",
     "[BOOT_TESTS:START]\n[TESTS_COMPLETE:4/4]\n[BOOT_TESTS:PASS]\n" + GREETING,
     "quick", True, True),
    ("a passing verdict printed after the greeting passes quick",
     "[BOOT_TESTS:START]\n" + GREETING + "@@PAUSE@@\n[TESTS_COMPLETE:1/1]\n[BOOT_TESTS:PASS]\n",
     "quick", True, True),
    ("a kernel without boot tests keeps the greeting-only quick check",
     GREETING, "quick", False, True),
    ("the kernel's GIC startup line and passing verdict pass full POST",
     PASSING_POST, "full", True, True),
    ("the kernel's GIC startup line and passing verdict pass interrupt mode",
     PASSING_POST, "interrupt", True, True),
]


def main():
    failures = 0
    with tempfile.TemporaryDirectory(prefix="arm64-boot-verdict-") as temporary:
        scratch = Path(temporary)
        tree(scratch)
        for name, serial, mode, boot_tests, passes in CASES:
            status, output = run(scratch, serial, mode, boot_tests)
            if (status == 0) != passes:
                failures += 1
                want = "exit 0" if passes else "a non-zero exit"
                print(f"FAIL: {name}: expected {want}, got exit {status}\n{output}")
            else:
                print(f"ok: {name} (exit {status})")
    print(f"{len(CASES) - failures} of {len(CASES)} passed")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
