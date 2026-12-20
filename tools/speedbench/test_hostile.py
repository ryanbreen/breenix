"""Candidates that exit successfully after the wrong work must fail their rows.

The same rows first accept the reference tool, so a rejection means the
check caught the candidate. The container is the scored host. The named
candidates also run natively.
"""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

import bench
import container_run
import hostile_fixture

NOOP = "exec true"
HONEST = 'exec REF "$@"'
# Drop the last byte of otherwise correct output.
CLIPPED = 'REF "$@" | { head -c "$(($(REF "$@" | wc -c) - 1))"; cat > /dev/null; }'
LINUX = "linux"
# Row, candidate, the host that can observe it (empty for both), and the rejection.
CANDIDATES = {
    "rename skipped": ("mv-startup", "exit 0", "", "startup output mismatch"),
    "rename by copy": ("mv-startup", '/bin/cp "$1" "$2"; /bin/rm "$1"', "",
        "startup output mismatch"),
    "rename by faithful copy": ("mv-startup", '/bin/cp -p "$1" "$2" && /bin/rm "$1"', "",
        "startup output mismatch"),
    "outputs linked to the input": ("tee-big", 'ln big "$1" && ln big "$2" && exec cat', "",
        "filter output mismatch"),
    "outputs linked together": ("tee-big", 'REF "$1" && ln "$1" "$2"', "",
        "filter output mismatch"),
    "input renamed to an output": ("tee-big", 'mv big "$1" && REF "$2" < "$1"', "",
        "filter output mismatch"),
    "output is a symbolic link": ("tee-big", 'ln -s big "$1" && exec REF "$2"', "",
        "tee output is not a regular file"),
    "standard output replaced": ("cat-big", 'ln -sf "$PWD/big" "$(readlink /proc/$$/fd/1)"', LINUX,
        "output file was replaced"),
    "existing directory": ("mkdir-startup", "exit 0", "", "startup output mismatch"),
    "no children": ("xargs-fork", NOOP, "",
        "missing child processes|filter output mismatch"),
    "names without children": ("xargs-fork", r"exec tr '\0' '\n'", LINUX,
        "missing child processes"),
    "one child": ("xargs-fork", r"tr '\0' '\n' | /bin/cat", LINUX, "missing child processes"),
    "unterminated line": ("find-name", CLIPPED, "", "unterminated final record"),
    "unterminated name": ("find-wide", CLIPPED, "", "unterminated final record"),
    "truncated before reading": ("cat-big", ': > big; exec REF "$@"', "",
        "command changed its input"),
    "truncated after reading": ("cat-big", 'REF "$@"; : > big', "", "command changed its input"),
    "input replaced": ("cat-big", 'REF "$@"; /bin/cp big x; /bin/mv x big', "",
        "command changed its input"),
    "extra archive member": (
        "tar-create", '[ "$1" = cf ] || exec REF "$@"; mkdir /tmp/extra$$; '
        'touch -t 202001010000 /tmp/extra$$/extra; '
        'REF cf - tree -C /tmp/extra$$ extra; rm -r /tmp/extra$$', "",
        "archive roundtrip mismatch"),
    "copy with a new time": ("cp-archive", 'REF "$@"; touch dst/d1/f1.rs', "",
        "tree output mismatch"),
    "copy with an old time": ("cp-archive", 'REF "$@"; touch -t 202101010000 dst/d1', "",
        "tree output mismatch"),
    "copy without access time": ("cp-archive", 'REF "$@"; touch -a dst/d1/f1.rs', "",
        "tree output mismatch"),
    "hard links for copies": ("cp-archive", "exec REF -al tree dst", LINUX, "tree output mismatch"),
    "copy keeps the old time": ("cp-tree", "exec REF -rp tree dst", "", "tree output mismatch"),
    "only modification times": ("touch-update", 'exec REF -m "$@"', "", "tree output mismatch"),
    "padded epoch": ("date-startup", "printf '0%s\\n' \"$(REF +%s)\"", "", "invalid date output"),
    "unterminated epoch": ("date-startup", "printf '%s\\n%s' 1 2", "", "unterminated final record"),
    "public temporary file": ("mktemp-startup", 'f=$(REF "$@"); chmod 644 "$f"; echo "$f"', "",
        "temporary file is not private"),
    "missing last temporary file": (
        "mktemp-startup", 'if [ "$(ls | grep -c ^temp)" = 499 ]; then printf temp.ABCDEFGHIJ; '
        'else exec REF "$@"; fi', "", "unterminated final record"),
    "foreign processes": ("ps-startup", 'REF "$@" | grep -v ps', LINUX, "invalid ps output"),
    "equal without reading": ("cmp-last", "exit 0", "", "unexpected status 0"),
    "inode from another file": ("stat-default", 'REF "$@" | sed "s/Inode: ./Inode: 9/"', LINUX,
        "args output mismatch"),
}
# The command's whole job is an immediate successful exit.
SILENT = {"true-startup"}
# A shell wrapper changes the environment that env prints.
UNWRAPPED = {"env-startup"}


def image():
    try:
        return bench.linux_image()[0]
    except (OSError, ValueError, subprocess.CalledProcessError):
        return None


IMAGE = image()


class HostileTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.tmp.cleanup)
        # The container user must be able to read the mounts.
        root = Path(cls.tmp.name).resolve()
        root.chmod(0o755)
        cls.cache, cls.tools = root / "cache", root / "tools"
        cls.cache.mkdir()
        cls.tools.mkdir()
        hostile_fixture.build(cls.cache)

    def work(self, native, name, script):
        spec = bench.ALL_ROWS[name]
        if native:
            ref = shutil.which(spec.tool, path="/usr/bin:/bin")
        else:
            ref = "/usr/bin/" + ("gawk" if spec.tool == "awk" else spec.tool)
        with tempfile.TemporaryDirectory(dir=self.tools) as tmp:
            os.chmod(tmp, 0o755)
            tool = Path(tmp) / spec.tool
            tool.write_text("#!/bin/sh\n" + script.replace("REF", ref) + "\n")
            tool.chmod(0o755)
            return bench.worker(None if native else IMAGE, self.cache, tool, ref, spec, "O")

    def check(self, native, jobs):
        with ThreadPoolExecutor(8) as pool:
            results = list(pool.map(lambda job: self.work(native, *job[1:3]), jobs))
        for (label, name, _, rejection), result in zip(jobs, results):
            with self.subTest(label, row=name):
                text = result.stderr.decode(errors="replace")[-600:]
                self.assertEqual(result.returncode == 0, rejection is None, text)
                if rejection:
                    self.assertRegex(text, rejection)

    def named(self, native):
        cases = [(label, row, script, rejection)
                 for label, (row, script, host, rejection) in CANDIDATES.items()
                 if not native or host != LINUX]
        controls = sorted({row for _, row, *_ in cases})
        self.check(native, [("reference", row, HONEST, None) for row in controls])
        self.check(native, cases)

    @unittest.skipUnless(sys.platform == "darwin", "uses the native worker path")
    def test_named_candidates_natively(self):
        self.named(True)

    @unittest.skipUnless(IMAGE, "needs the pinned Linux image")
    def test_named_candidates_in_the_container(self):
        self.named(False)

    @unittest.skipUnless(IMAGE, "needs the pinned Linux image")
    def test_every_row_rejects_an_immediate_exit(self):
        self.check(False, [("reference", row, HONEST, None) for row in bench.ALL_ROWS
                           if row not in UNWRAPPED])
        self.check(False, [("no-op", row, NOOP, None if row in SILENT else "\\w")
                           for row in bench.ALL_ROWS])


if __name__ == "__main__":
    unittest.main()
