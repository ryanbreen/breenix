"""Check the built ARM watchdog's MMIO instruction forms for HVF."""
from pathlib import Path
import os
import re
import shutil
import subprocess
import unittest

from host_check_inputs import require_tools

ROOT = Path(__file__).resolve().parents[1]


class WatchdogMmio(unittest.TestCase):
    def test_device_accesses_have_no_register_writeback(self):
        default_target = ROOT / 'target/host-checks/kernel-arm64'
        kernel = Path(os.environ.get('BREENIX_ARM_KERNEL',
                                     default_target / 'aarch64-breenix-kernel/release/kernel-aarch64'))
        llvm = Path('/opt/homebrew/opt/llvm/bin')
        nm = shutil.which('llvm-nm') or str(llvm / 'llvm-nm')
        objdump = shutil.which('llvm-objdump') or str(llvm / 'llvm-objdump')
        require_tools(self, nm, objdump)
        if 'BREENIX_ARM_KERNEL' not in os.environ:
            subprocess.run(['cargo', 'build', '--release', '--target', 'aarch64-breenix-kernel.json',
                            '-Z', 'build-std=core,alloc', '-Z', 'build-std-features=compiler-builtins-mem',
                            '-p', 'kernel', '--bin', 'kernel-aarch64', '--target-dir', default_target],
                           cwd=ROOT, check=True)
        symbols = subprocess.check_output([nm, '-n', '-C', str(kernel)], text=True).splitlines()
        paths = [i for i, line in enumerate(symbols)
                 if 'kernel::drivers::watchdog_round::feed::' in line
                 or ('kernel::drivers::i6300esb::Watchdog' in line and '::new::' in line)]
        self.assertGreaterEqual(len(paths), 2, 'expected feeding and watchdog initialization paths')
        for index in paths:
            start = int(symbols[index].split()[0], 16)
            end = next(int(line.split()[0], 16) for line in symbols[index + 1:]
                       if int(line.split()[0], 16) > start)
            assembly = subprocess.check_output([objdump, '-d', '--start-address=' + hex(start),
                                                '--stop-address=' + hex(end), str(kernel)], text=True)
            # The ordered ECAM/BAR accesses are inline load/store + dsb osh
            # pairs. Ordinary PCI catalogue and stack loads may use writeback.
            instructions = re.findall(r'^\w+:\s+[0-9a-f]+\s+(.+)$', assembly, re.M)
            accesses = [previous for previous, current in zip(instructions, instructions[1:])
                        if re.fullmatch(r'dsb\s+osh', current.strip())]
            self.assertTrue(accesses, assembly)
            for access in accesses:
                self.assertRegex(access, r'^(?:ldr|str)(?:b|h)?\s+w\d+,\s*\[x\d+\](?:\s*//.*)?$',
                                 assembly)


if __name__ == '__main__':
    unittest.main()
