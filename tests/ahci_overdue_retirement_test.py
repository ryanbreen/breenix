#!/usr/bin/env python3
"""A command its waiter never retires still times out (DEV-61(2b)).

On the R240 trial kernel c2e39f77 the watchdog feeder owned AHCI port 0 with
command 78701 finished in the HBA (CI 0, TFD 0x50) but unretired, and nothing
acted on it for 460 s: the driver's only deadline was the waiter's own wait,
and the waiter could not run. The driver's overdue scan runs off the waiter's
CPU. This test drives its production body against an AHCI 1.3.1 register
model: a latched completion with PxIE 0 is retired once its deadline and the
grace pass, a command still running is reported once and left to its owner,
an error keeps its status for the waiter's receipt, and an owner holding the
port too long is reported once.
"""

from pathlib import Path
import re
import subprocess
import tempfile
import unittest

from ahci_poller_race_test import function

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "kernel/src/drivers/ahci/mod.rs"
FIXTURE = ROOT / "tests/fixtures/ahci_overdue_model.rs"

FUNCTIONS = ("retire_overdue_commands", "report_stalled_owner", "slot0_can_retire",
             "save_command_errors", "ack_port_interrupt", "record_lost_notification")
STATICS = ("PORT_ARMED_AT_NS", "PORT_OWNED_SINCE_NS", "PORT_OVERDUE_REPORTED", "PORT_STALL_REPORTED")


class OverdueRetirement(unittest.TestCase):
    def test_overdue_commands_time_out_without_their_waiter(self):
        source = SOURCE.read_text()
        self.assertTrue("fn retire_overdue_commands(" in source,
                        "the driver has no deadline that runs without the command's waiter")
        constants = re.findall(
            r"(?m)^const (?:HBA_IS|PORT_(?:CI|IS|IE|TFD|SERR)|(?:PXIS|PXIE|PORT_TFD)_[A-Z0-9_]+|"
            r"AHCI_TIMEOUT_SECS|OVERDUE_GRACE_NS|OWNER_STALL_NS): [^=]+=[^;]+;",
            source,
        )
        # One line each; an array initializer holds a `;` of its own.
        statics = [re.search(r"(?m)^static " + name + r": .*;$", source)[0] for name in STATICS]
        registers = "#[derive(Clone, Copy)]\n" + re.search(r"struct TimeoutRegisters \{[^}]+\}", source)[0]
        driver = "\n".join(constants + statics + [registers] + [function(source, name) for name in FUNCTIONS])
        # The scan is x86's; exercise it, and the helpers' x86 branches, on any build host.
        driver = driver.replace('target_arch = "aarch64"', 'feature = "model_arm"')
        driver = driver.replace('target_arch = "x86_64"', 'not(feature = "model_arm")')
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            (path / "host.rs").write_text(FIXTURE.read_text() + "\n" + driver + "\n")
            subprocess.run(["rustc", "--edition=2021", "--test", str(path / "host.rs"), "-o", str(path / "host")],
                           check=True, timeout=60)
            subprocess.run([str(path / "host"), "--test-threads=1"], check=True, timeout=30)


if __name__ == "__main__":
    unittest.main()
