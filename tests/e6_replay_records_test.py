#!/usr/bin/env python3
"""The D1 and self-host Mac twin replays describe the tool target the guest stages.

rust_host_stage.py pins the hosted toolchain's tool target (its rlibs, both
target specifications, libc.a and linker.ld) from toolchain/rust-host/e6/<arch>.json.
For the d1 and self-host suites it then compares those inputs with the Mac twin
replay they are measured against (toolchain/rust-host/{d1,selfhost}/<arch>-mac.json),
so each replay must record exactly the E6 inputs, or staging refuses them.
"""
import json
from pathlib import Path
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
RECORDS = ROOT / 'toolchain/rust-host'
sys.path.insert(0, str(ROOT / 'scripts/rust-host'))
sys.path.insert(0, str(ROOT / 'scripts'))
import e6_toolchain  # noqa: E402


def staged_tool_target(arch):
    """The tool-target inputs staging pins, by staged name, with their SHA-256."""
    record = json.loads((RECORDS / f'e6/{arch}.json').read_text())
    pins = {f'sysroot/{name}': digest for name, digest in e6_toolchain.sysroot_pins(record, arch).items()}
    pins.update(record['targets'])
    pins.update({f'lib/{name}': facts['sha256']
                 for name, facts in ((key.removeprefix('lib/tools/'), value)
                                     for key, value in e6_toolchain.tool_inputs(record).items())})
    return pins


class ReplayRecords(unittest.TestCase):
    def test_the_self_host_replays_record_the_e6_tool_target(self):
        for arch in ('x86_64', 'aarch64'):
            with self.subTest(arch=arch):
                replay = json.loads((RECORDS / f'selfhost/{arch}-mac.json').read_text())['inputs']
                staged = staged_tool_target(arch)
                # The replay keeps the Mac's lib/tools layout for the guest's lib/.
                recorded = {('lib/' + name.removeprefix('lib/tools/') if name.startswith('lib/tools/') else name):
                            facts['sha256'] for name, facts in replay.items()
                            if name.startswith((f'sysroot/lib/rustlib/{arch}-breenix/', 'targets/', 'lib/tools/'))}
                self.assertEqual(recorded, staged)

    def test_the_d1_replay_records_the_e6_tool_target(self):
        replay = json.loads((RECORDS / 'd1/x86_64-mac.json').read_text())['inputs']
        staged = staged_tool_target('x86_64')
        recorded = {name.removeprefix('fixture/'): facts['sha256'] for name, facts in replay.items()}
        self.assertTrue(recorded)
        for name, digest in recorded.items():
            self.assertEqual(staged.get(name), digest, name)
        # The record names the staged tool-target rlibs and link inputs, the hosted spec aside.
        self.assertEqual({name for name in staged if not name.endswith('-hosted.json')}, set(recorded))


if __name__ == '__main__':
    unittest.main()
