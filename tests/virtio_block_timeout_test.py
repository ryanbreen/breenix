#!/usr/bin/env python3
"""Run the production shared virtio-blk completion policy with a fixed clock."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
HARNESS = r'''
use std::cell::Cell;

#[path = "@WAIT@"]
mod blk_wait;

fn main() {
    const SECOND: u64 = 1_000_000_000;
    for (sleepable, expected, seconds) in [
        (false, Err(blk_wait::WaitError::BootstrapDeadline), 30),
        (true, Ok(()), 31),
    ] {
        let now = Cell::new(0);
        let result = blk_wait::wait_for_request(
            sleepable,
            30 * SECOND,
            || now.get(),
            || {
                now.set(now.get() + SECOND);
                Ok(now.get() >= 31 * SECOND)
            },
            || false,
            |_| {},
        );
        assert_eq!(result, expected);
        assert_eq!(now.get(), seconds * SECOND);
    }
}
'''


class VirtioBlockTimeout(unittest.TestCase):
    def test_late_completion_exceeds_only_the_early_boot_deadline(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "check.rs"
            binary = Path(directory) / "check"
            source.write_text(HARNESS.replace("@WAIT@", str(ROOT / "kernel/src/drivers/virtio/blk_wait.rs")))
            subprocess.run(["rustc", "--edition=2021", "-Dwarnings", str(source), "-o", str(binary)],
                           check=True, timeout=30)
            subprocess.run([str(binary)], check=True, timeout=10)


if __name__ == "__main__":
    unittest.main()
