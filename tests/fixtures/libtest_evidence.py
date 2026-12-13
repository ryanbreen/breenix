"""Run Rust host fixtures whose printed evidence is parsed by Python."""

import os
import subprocess


def run_with_evidence(binary, *test_args, check=False):
    # Keep println! output in libtest's per-test buffer until status lines
    # are complete. An inherited nocapture setting would bypass that buffer.
    env = os.environ.copy()
    env.pop("RUST_TEST_NOCAPTURE", None)
    return subprocess.run(
        [str(binary), "--show-output", *test_args],
        check=check, capture_output=True, text=True, env=env,
    )
