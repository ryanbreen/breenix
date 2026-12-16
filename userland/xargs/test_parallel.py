"""Linux host check. Pass the xargs binary as the first argument."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

XARGS = Path(sys.argv.pop(1)).resolve()


def wait_for(predicate):
    deadline = time.monotonic() + 5
    while not predicate():
        if time.monotonic() >= deadline:
            raise AssertionError("child synchronization timed out")
        time.sleep(0.01)


class Parallel(unittest.TestCase):
    def test_inherited_child(self):
        # Leave a completed child for the exec'd process without reaping it.
        for parallel in ("-P1", "-P2"):
            with self.subTest(parallel=parallel):
                p = subprocess.run([sys.executable, __file__, XARGS, "--inherit", parallel, "-n1", "echo"],
                                   input=b"a b c\n", capture_output=True)
                self.assertEqual(p.returncode, 0, p.stderr)
                self.assertEqual(sorted(p.stdout.splitlines()), [b"a", b"b", b"c"])

    def test_slot(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for gate in ("first", "second"):
                os.mkfifo(root / gate)
            # Both children stay alive until xargs has blocked for a slot.
            script = 'if [ "$1" = third ]; then touch done; else touch "$1.ready"; read x < "$1"; fi'
            with subprocess.Popen([XARGS, "-P2", "-n1", "sh", "-c", script, "sh"],
                                  cwd=root, stdin=subprocess.PIPE) as proc:
                proc.stdin.write(b"first second third\n")
                proc.stdin.close()
                wait_for(lambda: len(list(root.glob("*.ready"))) == 2 and
                         "\nState:\tS" in Path(f"/proc/{proc.pid}/status").read_text())
                (root / "second").write_text("go\n")
                try:
                    wait_for(lambda: (root / "done").exists())
                finally:
                    (root / "first").write_text("go\n")
                self.assertEqual(proc.wait(), 0)

    def test_abort(self):
        with subprocess.Popen([XARGS, "-P0", "-n1", "sh", "-c", 'echo $$; exit 255'],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
            proc.stdin.write(b"one\n")
            proc.stdin.flush()
            pid = int(proc.stdout.readline())
            status = Path(f"/proc/{pid}/status")
            wait_for(lambda: not status.exists() or "\nState:\tZ" in status.read_text())
            output, _ = proc.communicate(b"two\n")
            self.assertEqual(proc.returncode, 124)
            self.assertEqual(output, b"")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--inherit"]:
        pid = os.fork()
        if not pid:
            os._exit(255)
        os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)
        os.execv(XARGS, [XARGS, *sys.argv[2:]])
    unittest.main()
