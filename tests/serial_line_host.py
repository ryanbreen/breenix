"""Build and run the production ARM serial queue with a host UART and scheduler."""
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def run_cases(prefix, test_count):
    with tempfile.TemporaryDirectory(prefix="serial-line-") as directory:
        probe = Path(directory) / "serial"
        subprocess.run(
            ["rustc", "--test", "--edition=2021", "-Dwarnings",
             str(ROOT / "tests/fixtures/serial_line_host.rs"), "-o", str(probe)],
            check=True, timeout=30,
        )
        result = subprocess.run(
            [str(probe), prefix, "--test-threads=1"], capture_output=True,
            text=True, timeout=20,
        )
        if result.returncode or f"{test_count} passed" not in result.stdout:
            raise AssertionError(result.stdout + result.stderr)
