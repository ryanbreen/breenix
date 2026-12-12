"""Keep a dropped context alive through its final synchronous GPU request."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


def run_retire_fixture(test, *names):
    """Build tests/fixtures/gpu_retire.rs over kernel/src/gpu/retire.rs and run `names`."""
    source = (ROOT / 'tests/fixtures/gpu_retire.rs').read_text().replace('@ROOT@', str(ROOT))
    priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory)
        (path / 'retire.rs').write_text(source)
        build = subprocess.run(priority + ['rustc', '--edition=2021', '--test', '-Dwarnings',
                                           str(path / 'retire.rs'), '-o', str(path / 'retire')],
                               capture_output=True, text=True)
        test.assertEqual(build.returncode, 0, build.stdout + build.stderr)
        run = subprocess.run([str(path / 'retire'), '--exact', *names], capture_output=True, text=True)
        test.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        test.assertIn(f'{len(names)} passed', run.stdout)


class ContextSyncLifetime(unittest.TestCase):
    def test_dropped_context_waits_for_sync_completion(self):
        run_retire_fixture(self, 'a_dying_compositor_keeps_its_device_context_until_its_sync_drain_returns',
                           'a_reserved_destroy_retires_through_its_slot')


if __name__ == '__main__':
    unittest.main()
