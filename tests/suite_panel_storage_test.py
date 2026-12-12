"""Measure retention of text panel reasons using the runner storage helpers."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class PanelStorage(unittest.TestCase):
    def test_production_boundary(self):
        manifest = json.loads((ROOT / "docs/suites/console.json").read_text())
        cases = sum(len(category["cases"]) for category in manifest["categories"])
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / 'check'
            subprocess.run(['rustc', '--edition=2021', '--test', '-Dwarnings',
                            str(ROOT / 'tests/fixtures/suite_panel_storage.rs'), '-o', str(binary)], check=True)
            subprocess.run([str(binary), '--test-threads=1'], check=True,
                           env=dict(os.environ, PANEL_CASES=str(cases)))


if __name__ == '__main__':
    unittest.main()
