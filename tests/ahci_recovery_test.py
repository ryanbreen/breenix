#!/usr/bin/env python3
"""A port's recovery and its stop, against a model of the port's registers.

A disk can be replaced while its port is idle. The next command must then wait for
an IDENTIFY, and must not reach the new disk with the old one's geometry. A port
whose engines do not stop must say so, because the HBA may still use the memory
its address registers name (AHCI 1.3.1, 3.3, 6.2.2.1, 10.1.2, and 10.4.2).
"""

from pathlib import Path
import re
import subprocess
import tempfile
import unittest

from ahci_poller_race_test import function

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "kernel/src/drivers/ahci/mod.rs"
FIXTURE = ROOT / "tests/fixtures/ahci_recovery_model.rs"

FUNCTIONS = ("ack_port_interrupt", "clear_port_errors", "port_quiescent", "link_ready", "wait_for_recovery", "ensure_port_ready",
             "recover_stopped_port", "recover_failed_command", "admit_command")


class Recovery(unittest.TestCase):
    def test_a_changed_link_and_a_port_that_does_not_stop(self):
        source = SOURCE.read_text()
        constants = re.findall(
            r"(?m)^const (?:HBA_IS|PORT_(?:IS|IE|CMD|TFD|SSTS|SCTL|SERR|SACT|CI)|"
            r"PORT_(?:READY|STOPPING|RESET_REQUIRED|OFFLINE|RECOVERY_QUEUED)|"
            r"(?:PXIS|PXIE|PXSERR|PORT_TFD|PORT_CMD|SSTS|SCTL)_[A-Z0-9_]+|AHCI_TIMEOUT_SECS): [^=]+=[^;]+;",
            source,
        )
        port = "impl Port {\n" + function(source, "stop_cmd") + "\n}"
        driver = "\n".join(constants + [function(source, name) for name in FUNCTIONS] + [port])
        driver = driver.replace('target_arch = "aarch64"', 'feature = "model_arm"')
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            (path / "host.rs").write_text(FIXTURE.read_text() + "\n" + driver + "\n")
            subprocess.run(["rustc", "--edition=2021", "--test", str(path / "host.rs"), "-o", str(path / "host")],
                           check=True, timeout=60)
            subprocess.run([str(path / "host"), "--test-threads=1"], check=True, timeout=30)


if __name__ == "__main__":
    unittest.main()
