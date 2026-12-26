#!/usr/bin/env python3
"""Run the kernel's terminal hangup on the host: who gets SIGHUP and SIGCONT, and how often."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = Path(__file__).with_name("fixtures")


def source(path):
    return (ROOT / path).read_text()


def function(code, name):
    start = code.index(f"fn {name}(")
    body = code.index("{", start)
    depth = 1
    end = body + 1
    while depth:
        depth += (code[end] == "{") - (code[end] == "}")
        end += 1
    return code[start:end]


def check(name, **parts):
    code = (FIXTURES / f"{name}.rs").read_text()
    for field, value in parts.items():
        code = code.replace(f"// @{field}@", value)
    # Keep generated sources out of the checkout, including panic output paths.
    with tempfile.TemporaryDirectory() as scratch:
        path = Path(scratch)
        (path / "check.rs").write_text(code)
        subprocess.run(
            ["rustc", "--edition=2021", "check.rs", "-o", "check"],
            cwd=path, check=True, timeout=20,
        )
        subprocess.run(["./check"], cwd=path, check=True, timeout=5)


class SessionHangup(unittest.TestCase):
    def test_hangup_alerts_the_leader_and_foreground_job(self):
        ctty = source("kernel/src/tty/ctty.rs")
        check(
            "session_hangup",
            HANGUP=function(ctty, "hangup_ref"),
            HANG_UP_GROUP=function(ctty, "hang_up_group"),
            LEADER_EXIT=function(ctty, "finish_session_exit"),
        )


if __name__ == "__main__":
    unittest.main()
