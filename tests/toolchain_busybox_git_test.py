"""Exercise the toolchain's pinned blob export without a bundle or checkout history."""

import hashlib
import importlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


class BusyBoxGitTest(unittest.TestCase):
    def test_export_uses_git_243_arguments_and_disables_lazy_fetch(self):
        scripts = Path(__file__).resolve().parents[1] / "scripts"
        with mock.patch.object(sys, "path", [str(scripts), *sys.path]):
            image = importlib.import_module("toolchain-image")

        # Keep the fixture independent of the caller's Git index and configuration.
        with (tempfile.TemporaryDirectory() as temp,
              mock.patch.dict(os.environ, clear=True, PATH=os.environ["PATH"], HOME=temp,
                              GIT_CONFIG_NOSYSTEM="1", GIT_NO_LAZY_FETCH="0")):
            root = Path(temp)
            subprocess.run(["git", "init", "-q", "-b", "main"], cwd=root, check=True)
            data = b"pinned\xff\n"
            (root / "config").write_bytes(data)
            subprocess.run(["git", "add", "config"], cwd=root, check=True)
            tree = subprocess.check_output(["git", "write-tree"], cwd=root, text=True).strip()
            (root / "config").write_bytes(b"changed\n")

            inputs = {image.BUSYBOX / "config": hashlib.sha256(data).hexdigest()}
            with (mock.patch.object(image, "ROOT", root),
                  mock.patch.object(image, "BUSYBOX_REVISION", tree),
                  mock.patch.object(image, "busybox_inputs", return_value=inputs),
                  mock.patch.object(subprocess, "run", wraps=subprocess.run) as run):
                image.stage_busybox(root / "out")
                self.assertEqual(os.environ["GIT_NO_LAZY_FETCH"], "0")
            run.assert_called_once()
            self.assertEqual(run.call_args.args[0], ["git", "cat-file", "blob", f"{tree}:config"])
            self.assertEqual(run.call_args.kwargs["env"]["GIT_NO_LAZY_FETCH"], "1")
            self.assertEqual((root / "out/busybox/config").read_bytes(), data)
