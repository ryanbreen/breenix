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
        commands = re.findall(r'^\s*(printf .*) > "?' + re.escape(destination) + r'/(hosts|resolv.conf|services)"?$', source, re.M)
        self.assertEqual(len(commands), 3)
        etc = directory / 'etc'
        etc.mkdir()
        script = '\n'.join(command + ' > ' + shlex.quote(str(etc / filename)) for command, filename in commands)
        subprocess.run(['/bin/bash', '-e', '-c', script], check=True, env=dict(os.environ, DNS_SERVER='10.211.55.1'))
        self.assertEqual((etc / 'hosts').read_bytes(), b'127.0.0.1 localhost\n::1 localhost\n')
        self.assertEqual((etc / 'resolv.conf').read_bytes(), b'nameserver 10.211.55.1\n')

        self.assertIn(b'http 80/tcp www\n', (etc / 'services').read_bytes())

    def test_private_target_disk_nameservers_read_back(self):
        debugfs = '/opt/homebrew/opt/e2fsprogs/sbin/debugfs'
        mke2fs = '/opt/homebrew/opt/e2fsprogs/sbin/mke2fs'
        if not Path(debugfs).exists():
            debugfs = shutil.which('debugfs')
            mke2fs = shutil.which('mke2fs')
        self.assertTrue(debugfs and mke2fs, 'e2fsprogs required for disk verification')
        with tempfile.TemporaryDirectory() as temporary:
            disk = Path(temporary) / 'target.img'
            subprocess.run([mke2fs, '-q', '-t', 'ext2', '-F', str(disk), '8192'], check=True)
            subprocess.run([debugfs, '-w', '-R', 'mkdir /etc', str(disk)], check=True, capture_output=True)
            for server in ['10.0.2.3', '10.211.55.1', 'dhcp', '10.0.2.3']:
                subprocess.run(['/bin/bash', str(ROOT / 'scripts/write-resolv-conf.sh'), str(disk), server], check=True)
                result = subprocess.run([debugfs, '-R', 'stat /etc/resolv.conf', str(disk)], check=True, capture_output=True)
                if server == 'dhcp':
                    self.assertIn(b'Type: symlink', result.stdout)
                    self.assertIn(b'Fast link dest: "/proc/net/pnp"\n', result.stdout)
                else:
                    self.assertIn(b'Type: regular', result.stdout)
                    result = subprocess.run([debugfs, '-R', 'cat /etc/resolv.conf', str(disk)], check=True, capture_output=True)
                    self.assertEqual(result.stdout, f'nameserver {server}\n'.encode())

    def test_retired_vmware_nat_nameserver_is_refused(self):
        with tempfile.TemporaryDirectory() as temporary:
            disk = Path(temporary) / 'target.img'
            disk.touch()
            result = subprocess.run(['/bin/bash', str(ROOT / 'scripts/write-resolv-conf.sh'), str(disk), '172.16.45.2'],
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 2)
            self.assertIn('Unsupported target DNS server', result.stderr)

    def test_native_path_seeds(self):
        with tempfile.TemporaryDirectory() as temporary:
            self.check_seeds(SCRIPT.read_text(), '$MOUNT_DIR/etc', Path(temporary))

    def test_docker_receives_one_complete_script_and_seeds(self):
        with tempfile.TemporaryDirectory() as temporary:
            repo = Path(temporary)
            for directory in ['scripts', 'userspace/programs/aarch64', 'fonts', 'target', 'stubs', 'docs/suites/frames', 'testdata']:
                (repo / directory).mkdir(parents=True, exist_ok=True)
            shutil.copy2(SCRIPT, repo / 'scripts/create_ext2_disk.sh')
            shutil.copy2(ROOT / 'docs/suites/frames/PROVENANCE.json', repo / 'docs/suites/frames')
            # The Docker fixture only records argv, so its output has no filesystem to inspect.
            (repo / 'scripts/check-layout.py').write_text('# layout is exercised by the disk read-back case\n')
            for name in ['time-zones.sh', 'locales.sh']:
                (repo / 'scripts' / name).write_text('#!/bin/sh\n: > "$1/UTC"\n')
                (repo / 'scripts' / name).chmod(0o755)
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
