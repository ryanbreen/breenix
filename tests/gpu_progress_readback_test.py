"""Exercise production progress-readback enrollment and DMA hold release."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class ProgressReadback(unittest.TestCase):
    def test_submission_uses_the_exclusion_predicate(self):
        core = (ROOT / 'kernel/src/gpu/mod.rs').read_text()
        self.assertIn('if progress::cpu_read_excludes(&c.resources, &written) {', core)

    def test_queueing_and_lifetime(self):
        source = (ROOT / 'tests/fixtures/gpu_progress.rs').read_text().replace('@ROOT@', str(ROOT))
        priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
        with tempfile.TemporaryDirectory(prefix='gpu-progress-') as directory:
            rust = Path(directory) / 'progress.rs'
            binary = Path(directory) / 'progress'
            rust.write_text(source)
            build = subprocess.run(priority + ['rustc', '--edition=2021', '--test', '-Dwarnings', str(rust),
                                               '-o', str(binary)], capture_output=True, text=True)
            self.assertEqual(build.returncode, 0, build.stdout + build.stderr)
            run = subprocess.run([str(binary)], capture_output=True, text=True)
            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
            self.assertIn('8 passed', run.stdout)


if __name__ == '__main__':
    unittest.main()
