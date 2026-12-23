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


class CaptureLibc(unittest.TestCase):
    """A fresh capture copies libc.a into the tool target only when it is the E6 archive."""

    def test_capture_takes_only_an_e6_libc_archive(self):
        import hashlib
        from unittest import mock
        import tempfile
        sys.path.insert(0, str(ROOT / 'tests'))
        from e6_release_inventory_test import MARKER, gnu_archive
        for arch in ('x86_64', 'aarch64'):
            with self.subTest(arch=arch), tempfile.TemporaryDirectory() as temp:
                repo = Path(temp)
                twin = repo / 'rustc'
                twin.write_bytes(b'twin')
                (repo / 'records/k5').mkdir(parents=True)
                (repo / f'records/k5/{arch}.json').write_text(
                    json.dumps({'mac_rustc_sha256': hashlib.sha256(b'twin').hexdigest()}))
                (repo / 'targets').mkdir()
                for name in e6_toolchain.target_files(arch):
                    for where in (repo, repo / 'targets'):
                        (where / name).write_text('{}')
                libc = repo / f'libs/libbreenix-libc/target/{arch}-breenix/release/libc.a'
                libc.parent.mkdir(parents=True)
                with mock.patch.multiple(e6_toolchain, ROOT=repo, RECORDS=repo / 'records',
                                         TARGETS=repo / 'targets'):
                    libc.write_bytes(gnu_archive('memcpy'))
                    with self.assertRaisesRegex(ValueError, 'not an E6 libc archive'):
                        e6_toolchain.capture(arch, twin, repo / 'out')
                    # An E6 archive passes the libc check; this fixture has no Rust fork next.
                    libc.write_bytes(gnu_archive(MARKER, 'memcpy'))
                    with self.assertRaises(FileNotFoundError):
                        e6_toolchain.capture(arch, twin, repo / 'out')
                self.assertFalse((repo / 'out').exists())


class RecordCommit(unittest.TestCase):
    def test_a_record_names_the_commits_its_capture_was_built_from(self):
        from unittest import mock
        import tempfile
        with tempfile.TemporaryDirectory() as temp:
            work = Path(temp)
            for name in ('twin', 'bld', 'ld-breenix.so', 'libc.so'):
                (work / name).write_bytes(name.encode())
            (work / 'capture').mkdir()
            # Neither commit is the one rust-fork.toml pins.
            (work / 'capture/generation.json').write_text(json.dumps({
                'compiler': {'sha256': e6_toolchain.sha256(work / 'twin')},
                'std_patch_sha256': e6_toolchain.sha256(e6_toolchain.OVERLAY),
                'targets': {'x86_64-breenix': {'fork_commit': 'a' * 40},
                            'x86_64-breenix-hosted': {'fork_commit': 'b' * 40}}}))
            with mock.patch.object(e6_toolchain, 'RECORDS', work / 'records'), \
                    mock.patch.object(e6_toolchain, 'corpus_digest', return_value=''):
                path = e6_toolchain.write_record('x86_64', work / 'capture', work / 'twin', work, work)
            fork = json.loads(path.read_text())['fork']
            self.assertEqual((fork['commit'], fork['hosted_commit']), ('a' * 40, 'b' * 40))


if __name__ == '__main__':
    unittest.main()
