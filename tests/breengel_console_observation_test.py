"""Observe the kernel screen after the production root-owner giveback."""
from pathlib import Path
import json
import os
import subprocess
import sys
import tempfile
import unittest
from gt710_display_restore_test import fixture_source
from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]


class ConsoleObservation(unittest.TestCase):
    def test_kernel_cases_observe_the_restored_mode(self):
        panel = (ROOT / 'userspace/programs/src/suite_breengel/window_cases/panel.rs').read_text()
        show = (ROOT / 'userspace/programs/src/suite_breengel/show.rs').read_text()
        # Both production cases use the same readback after releasing ownership.
        ribbon = item(show, 'fn panel_boot_ribbon(').split('ensure(give_back()>=0', 1)[1]
        kernel = item(panel, 'fn panel_kernel_screens(').split('let gave = give_back();', 1)[1]
        self.assertRegex(ribbon, r'let result\s*=\s*console_screen\(\)')
        self.assertRegex(kernel, r'let shown\s*=\s*console_screen\(\)')
        code = f'\ninclude!({json.dumps(str(ROOT / "tests/fixtures/breengel_console_observation.rs"))});\n'
        priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            (path / 'case.rs').write_text(fixture_source() + code)
            subprocess.run(priority + ['rustc', '--edition=2021', '--crate-name', 'gpu_abi',
                '--crate-type', 'rlib', str(ROOT / 'libs/gpu-abi/src/lib.rs'),
                '-o', str(path / 'libgpu_abi.rlib')], check=True)
            subprocess.run(priority + ['rustc', '--edition=2021', '--test', '-Dwarnings',
                '--extern', f'gpu_abi={path / "libgpu_abi.rlib"}', str(path / 'case.rs'),
                '-o', str(path / 'case')], check=True, env=dict(os.environ, BREENIX_SOURCE=str(ROOT)))
            subprocess.run([str(path / 'case'), 'kernel_screen_readback_', '--nocapture'], check=True)


if __name__ == '__main__':
    unittest.main()
