"""Exercise evidence capture when libtest would leave a status line open."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from fixtures.libtest_evidence import run_with_evidence


class LibtestEvidence(unittest.TestCase):
    def test_status_cannot_hide_the_first_row(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "fixture.rs"
            binary = source.with_suffix("")
            source.write_text(
                '#[test]\n'
                'fn emit_rows() {\n'
                '    println!("EVIDENCE first  {}", "a".repeat(390));\n'
                '    println!("EVIDENCE second {}", "b".repeat(544));\n'
                '}\n'
            )
            subprocess.run(
                ["rustc", "--edition=2021", "--test", "-Dwarnings", source, "-o", binary],
                check=True,
            )
            # Serial pretty mode prints "test emit_rows ... " before running the test.
            with patch.dict(os.environ, {"RUST_TEST_NOCAPTURE": "1"}):
                result = run_with_evidence(binary, "--test-threads=1", "--format=pretty", check=True)
        rows = [line for line in result.stdout.splitlines() if line.startswith("EVIDENCE ")]
        self.assertEqual(rows, ["EVIDENCE first  " + "a" * 390, "EVIDENCE second " + "b" * 544],
                         result.stdout)


if __name__ == "__main__":
    unittest.main()
