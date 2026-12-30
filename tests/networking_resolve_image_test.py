"""Check both image resolver seeds, including the real Docker shell argument."""
import json
import os
from pathlib import Path
import re
import shutil
import shlex
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / 'scripts/create_ext2_disk.sh'


class ResolverImageTests(unittest.TestCase):
    def check_seeds(self, source, destination, directory):
        commands = re.findall(r'^\s*(printf .*) > "?' + re.escape(destination) + r'/(hosts)"?$', source, re.M)
        self.assertEqual(len(commands), 1)
        etc = directory / 'etc'
        etc.mkdir()
        script = '\n'.join(command + ' > ' + shlex.quote(str(etc / filename)) for command, filename in commands)
        subprocess.run(['/bin/bash', '-e', '-c', script], check=True)
        self.assertEqual((etc / 'hosts').read_bytes(), b'127.0.0.1 localhost\n127.0.1.1 breenix\n::1 localhost\n')
        links = re.findall(r'^\s*ln -s (\S+) "?' + re.escape(destination) + r'/resolv.conf"?$', source, re.M)
        self.assertEqual(links, ['/run/resolv.conf'], 'init writes there what the network says')
        # The names of ports are a file of their own.
        self.assertRegex(source, r'cp -R "?(/etc-files|\$PROJECT_ROOT/userspace/programs/share/etc)/\.')
        self.assertIn('http 80/tcp www www-http\n', (ROOT / 'userspace/programs/share/etc/services').read_text())

    def test_native_path_seeds(self):
        with tempfile.TemporaryDirectory() as temporary:
            self.check_seeds(SCRIPT.read_text(), '$MOUNT_DIR/etc', Path(temporary))

    def test_docker_receives_one_complete_script_and_seeds(self):
        with tempfile.TemporaryDirectory() as temporary:
            repo = Path(temporary)
            for directory in ['scripts', 'userspace/programs/aarch64', 'fonts', 'target', 'stubs', 'docs/suites/frames', 'testdata']:
                (repo / directory).mkdir(parents=True, exist_ok=True)
            for script in [SCRIPT, SCRIPT.with_name('manuals.py')]:
                shutil.copy2(script, repo / 'scripts')
            shutil.copy2(ROOT / 'docs/suites/frames/PROVENANCE.json', repo / 'docs/suites/frames')
            # The Docker fixture only records argv, so its output has no filesystem to inspect.
            (repo / 'scripts/check-layout.py').write_text('# layout is exercised by the disk read-back case\n')
            for name in ['time-zones.sh', 'locales.sh']:
                (repo / 'scripts' / name).write_text('#!/bin/sh\n: > "$1/UTC"\n')
                (repo / 'scripts' / name).chmod(0o755)
            (repo / 'scripts/licenses.py').write_text('# fixture: no license texts\n')
            (repo / 'scripts/ca-certificates.py').write_text('# fixture: no certificates\n')
            for name in ['bcrypt-pbkdf', 'yescrypt-hash']:
                (repo / 'build' / name).mkdir(parents=True)
                (repo / 'build' / name / f'{name}.1').write_text('.Nd fixture\n')
            (repo / 'scripts/userspace-manifest.py').write_text('# fixture: manifest verified\n')
            # The image's manual pages are Wonderland's and Breenix's own.
            (repo / 'userland').symlink_to(ROOT / 'userland', target_is_directory=True)
            shutil.copytree(ROOT / 'userspace/commands/man', repo / 'userspace/commands/man')
            binaries = repo / 'userspace/programs/aarch64'
            capture = repo / 'docker-args.json'
            docker = repo / 'stubs/docker'
            docker.write_text('#!/usr/bin/env python3\nimport json,os,pathlib,sys\n'
                              'if sys.argv[1] == "run":\n'
                              ' pathlib.Path(os.environ["CAPTURE"]).write_text(json.dumps(sys.argv[1:]))\n'
                              ' name, = (arg.split("=", 1)[1] for arg in sys.argv if arg.startswith("OUTPUT_FILENAME="))\n'
                              ' (pathlib.Path(os.environ["OUTPUT_DIR"]) / name).write_bytes(b"fixture image")\n')
            docker.chmod(0o755)
            uname = repo / 'stubs/uname'
            uname.write_text('#!/bin/sh\necho Darwin\n')
            uname.chmod(0o755)
            # What earlier publishers left in testdata/: the seed, and the partial
            # copy an interrupted one left beside it (#3626 review Minor).
            stale = [repo / 'testdata/ext2-aarch64.img', repo / 'testdata/.ext2-aarch64.img.partial']
            for path in stale:
                path.write_bytes(b'stale seed')
            env = dict(os.environ, PATH=str(repo / 'stubs') + ':' + os.environ['PATH'],
                       CAPTURE=str(capture), OUTPUT_DIR=str(repo / 'target'))
            result = subprocess.run(['/bin/bash', str(repo / 'scripts/create_ext2_disk.sh'), '--arch', 'aarch64'],
                                    env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            args = json.loads(capture.read_text())
            self.assertEqual(args[-3:-1], ['sh', '-c'])
            self.assertIn('umount /mnt/ext2', args[-1])
            self.assertEqual((repo / 'target/ext2-aarch64.img').read_bytes(), b'fixture image')
            # The ARM64 seed stays out of testdata/, which host checks pack (#3624),
            # and the publisher removes what earlier runs left there.
            self.assertEqual([path.name for path in stale if path.exists()], [])
            self.check_seeds(args[-1], '/mnt/ext2/etc', repo)


if __name__ == '__main__':
    unittest.main()
