#!/usr/bin/env python3
"""Run the production admission loop with controlled publication progress.

kernel/src/fs/breenfs/vfs_admission.rs is built unmodified, without
cfg(test), against tests/fixtures/breenfs_admission.rs: the fixture's waits
reject a wait by the worker, which no publisher could end. The worker past
the limit publishes its own generation, a foreground writer waits for the
limit's progress and never publishes, with or without a worker running
(docs/plans/e3-page-cache.md 11.4, 11.5).
"""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class Admission(unittest.TestCase):
    def test_worker_publishes_before_waiting_for_dirty_room(self):
        vfs = (ROOT / 'kernel/src/fs/breenfs/vfs.rs').read_text()
        self.assertIn('#[path = "vfs_admission.rs"]\nmod admission;', vfs)
        source = (ROOT / 'tests/fixtures/breenfs_admission.rs').read_text().replace('@ROOT@', str(ROOT))
        with tempfile.TemporaryDirectory(prefix='breenix-breenfs-admission-') as directory:
            fixture = Path(directory) / 'admission.rs'
            binary = fixture.with_suffix('')
            fixture.write_text(source)
            subprocess.run(['rustc', '--edition=2021', '-Dwarnings', str(fixture), '-o', str(binary)],
                           check=True, timeout=60)
            result = subprocess.run([str(binary)], capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('3 admission cases passed', result.stdout)


if __name__ == '__main__':
    unittest.main()
