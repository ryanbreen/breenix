#!/usr/bin/env python3
"""scripts/disk-write-scratch.sh writes only the new image it was asked for."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


class Scratch(unittest.TestCase):
    def test_it_leaves_neighbouring_and_existing_files_alone(self):
        with tempfile.TemporaryDirectory() as name:
            tmp = Path(name)
            # A stand-in for the build and for the mkfs it makes.
            for path, body in {'bin/cargo': 'exit 0\n',
                               'target/release/breenfs-mkfs': 'printf VOLUME > "$3"\n'}.items():
                tool = tmp / path
                tool.parent.mkdir(parents=True)
                tool.write_text('#!/bin/sh\n' + body)
                tool.chmod(0o755)
            (tmp / 'out').mkdir()
            (tmp / 'scratch').mkdir()
            image, neighbour = tmp / 'out/foo.img', tmp / 'out/foo.img.volume'
            neighbour.write_text('mine')
            env = dict(os.environ, PATH=f"{tmp / 'bin'}:{os.environ['PATH']}",
                       CARGO_TARGET_DIR=str(tmp / 'target'), TMPDIR=str(tmp / 'scratch'))
            script = ROOT / 'scripts/disk-write-scratch.sh'

            def run():
                return subprocess.run([script, image], env=env, capture_output=True, text=True)

            made = run()
            self.assertEqual(made.returncode, 0, made.stderr)
            self.assertEqual(neighbour.read_text(), 'mine')
            data = image.read_bytes()
            self.assertTrue(data.startswith(b'BREENIX DISK WRITE TEST SCRATCH\n'))
            self.assertEqual((data[8192 * 512:][:6], len(data)), (b'VOLUME', 141312 * 512))
            self.assertEqual(list((tmp / 'scratch').iterdir()), [])
            self.assertEqual(run().returncode, 2)
            self.assertEqual(image.read_bytes(), data)


if __name__ == '__main__':
    unittest.main()
