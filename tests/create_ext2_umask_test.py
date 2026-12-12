"""The image builder's modes do not depend on its caller's umask.

vm-persistent.sh runs under umask 077 and builds its image with
create_ext2_disk.sh. Directories the builder creates without a table row, such as
/etc/breenix, took the caller's 0700 and kept the operator from reading
/etc/breenix/services and sntp-servers on the persistent install.
"""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class ImageUmaskTest(unittest.TestCase):
    def test_builder_creates_world_readable_directories_under_a_private_caller_umask(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            scripts = root / 'scripts'
            scripts.mkdir()
            (scripts / 'userspace-manifest.py').write_text('')
            installer = scripts / 'install-libc-busybox.sh'
            installer.write_text('#!/bin/sh\nexit 0\n')
            installer.chmod(0o755)
            (root / 'userspace/programs').mkdir(parents=True)
            (root / 'fonts').mkdir()
            frames = root / 'docs/suites/frames'
            frames.mkdir(parents=True)
            (frames / 'PROVENANCE.json').write_text('{}')
            source = (ROOT / 'scripts/create_ext2_disk.sh').read_text()
            # Everything the builder runs before it creates the image, then the
            # same mkdir -p the builder uses for /etc/breenix.
            prefix = source.split('# Ensure target directory exists', 1)[0]
            script = scripts / 'create_ext2_disk.sh'
            tree = root / 'tree'
            script.write_text(prefix + '\nmkdir -p "$UMASK_TEST_TREE/etc/breenix"\n')
            result = subprocess.run(['/bin/bash', '-c', 'umask 077; exec /bin/bash "$0"', str(script)],
                                    capture_output=True, text=True, env=dict(os.environ, UMASK_TEST_TREE=str(tree)))
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            for path in (tree / 'etc', tree / 'etc/breenix'):
                self.assertEqual(path.stat().st_mode & 0o777, 0o755, path)


if __name__ == '__main__':
    unittest.main()
