#!/usr/bin/env python3
"""The AHCI interrupt handler against a model of the HBA's interrupt registers.

The handler acknowledges status that the HBA goes on changing, so a completion can
come between any two of its register accesses. This drives the production handler
with the completion placed at each access in turn, by message and on a wired line,
and checks that the command is completed once, that its error is kept, and that
nothing stays asserted (AHCI 1.3.1, 5.3, 5.5.3, and 10.7).
"""

from pathlib import Path
import re
import subprocess
import tempfile
import unittest

from ahci_poller_race_test import function

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "kernel/src/drivers/ahci/mod.rs"
FIXTURE = ROOT / "tests/fixtures/ahci_interrupt_model.rs"

FUNCTIONS = ("handle_interrupt", "slot0_can_retire", "save_command_errors", "ack_port_interrupt", "admit_command")


class Interrupt(unittest.TestCase):
    def test_the_handler_keeps_every_completion(self):
        source = SOURCE.read_text()
        constants = re.findall(
            r"(?m)^const (?:HBA_IS|PORT_(?:CI|IS|IE|TFD|SERR)|(?:PXIS|PXIE|PORT_TFD)_[A-Z0-9_]+|"
            r"AHCI_MAX_CONCURRENT|AHCI_TRACKED_SLOT_MASK|ISR_LOOKS): [^=]+=[^;]+;",
            source,
        )
        driver = "\n".join(constants + [function(source, name) for name in FUNCTIONS])
        driver = driver.replace('target_arch = "aarch64"', 'feature = "model_arm"')
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            (path / "host.rs").write_text(FIXTURE.read_text() + "\n" + driver + "\n")
            subprocess.run(["rustc", "--edition=2021", "--test", str(path / "host.rs"), "-o", str(path / "host")],
                           check=True, timeout=60)
            subprocess.run([str(path / "host"), "--test-threads=1"], check=True, timeout=30)


if __name__ == "__main__":
    unittest.main()
