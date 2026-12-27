"""Check the public command names and the shell of an image."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class BasicLinks(unittest.TestCase):
    def test_replacements(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work) / 'image'
            bins = Path(work) / 'bins'
            bins.mkdir()
            names = 'basename dirname echo env printf sleep test which'.split()
            names.extend('od hexdump'.split())
            names.extend('cp mv install dd chmod chown chgrp'.split())
            names.extend('date df du ls stat touch tree'.split())
            names += 'arch groups id link logname mkfifo mknod nproc sync tty uname unlink whoami'.split()
            (bins / 'mount.elf').write_text('mount')
            names.extend('mkdir rmdir rm ln cat head tail wc tee truncate mktemp readlink realpath'.split())
            names.extend('cut paste comm expand unexpand fold nl tac rev'.split())
            names.extend('sort uniq tr shuf split'.split())
            names.extend('find xargs grep egrep fgrep'.split())
            names.extend('sed awk diff cmp patch hwclock'.split())
            names.extend('bc dc expr seq cksum md5sum sha1sum sha256sum sha512sum'.split())
            for name in names:
                (bins / f'{name}.elf').write_text(name)
            (bins / 'bracket.elf').write_text('bracket')
            (bins / 'psh.elf').write_text('psh')
            (bins / 'bash.elf').write_text('bash')
            (bins / 'mkfs-ext4.elf').write_text('mkfs-ext4')
            extra = 'gawk tput tset getconf join column hd xxd strings basenc base64 base32 dos2unix unix2dos getopt cal'.split()
            extra.extend('sha224sum sha384sum b2sum sysctl'.split())
            for name in extra:
                (bins / f'{name}.elf').write_text(name)
            (root / 'etc/breenix').mkdir(parents=True)
            (root / 'etc/passwd').touch()
            subprocess.run(['sh', ROOT / 'scripts/install-layout.sh', root, bins,
                            ROOT / 'libs/libbreenix/src/layout.tsv'], check=True,
                           env=dict(os.environ, BREENIX_EXT2_OWNERS=str(bins / 'owners')))
            # The image has no second command corpus beside the userland.
            self.assertFalse(os.path.lexists(root / 'usr/libexec/breenix/libc'))
            self.assertFalse(os.path.lexists(root / 'usr/local/libc'))
            # The shell is psh under each of its names.
            for name in ('sh', 'ash'):
                self.assertEqual(os.readlink(root / 'bin' / name), '../usr/bin/psh')
                self.assertEqual((root / 'bin' / name).read_text(), 'psh')
            self.assertEqual(os.readlink(root / 'bin/bash'), '../usr/bin/bash')
            self.assertEqual((root / 'usr/sbin/mkfs.ext4').read_text(), 'mkfs-ext4')
            # An ssh command by a user has no sbin on its path. The service tables say /sbin/mount.
            self.assertEqual((root / 'usr/bin/mount').read_text(), 'mount')
            self.assertFalse((root / 'usr/bin/mount').is_symlink())
            self.assertEqual(os.readlink(root / 'sbin/mount'), '../usr/bin/mount')
            for name in extra:
                self.assertEqual((root / 'usr/bin' / name).read_text(), name)
            # Debian's scripts name a command in either directory of a pair, or in /usr/sbin.
            for link, target in {'usr/bin/env': '../../bin/env', 'usr/bin/[': '../../bin/[', 'bin/gawk': '../usr/bin/gawk',
                                 'usr/bin/bash': None, 'usr/bin/sh': '../../bin/sh', 'sbin/mkfs.ext4': '../usr/sbin/mkfs.ext4',
                                 'usr/sbin/sysctl': '../bin/sysctl', 'sbin/sysctl': '../usr/sbin/sysctl',
                                 'usr/sbin/hwclock': '../../bin/hwclock'}.items():
                with self.subTest(link):
                    self.assertEqual(os.readlink(root / link) if (root / link).is_symlink() else None, target)
                    self.assertTrue((root / link).exists())
            self.assertTrue((root / 'usr/bin/sync').samefile(root / 'bin/sync'))
            for name in [*names, '[']:
                expected = 'bracket' if name == '[' else name
                self.assertEqual((root / 'bin' / name).read_text(), expected)

    def test_bu_without_its_names_stops_the_installation(self):
        with tempfile.TemporaryDirectory() as work:
            bins = Path(work) / 'bins'
            bins.mkdir()
            (bins / 'bu.elf').write_text('bu')

            def install(name):
                root = Path(work) / name
                (root / 'etc/breenix').mkdir(parents=True)
                (root / 'etc/passwd').touch()
                done = subprocess.run(['sh', ROOT / 'scripts/install-layout.sh', root, bins,
                                       ROOT / 'libs/libbreenix/src/layout.tsv'], stderr=subprocess.PIPE, text=True,
                                      env=dict(os.environ, BREENIX_EXT2_OWNERS=str(bins / 'owners')))
                return root, done

            _, done = install('without')
            self.assertNotEqual(done.returncode, 0)
            self.assertIn('bu-names.db', done.stderr)
            (bins / 'bu-names.db').write_text('[\ncat\n')
            root, done = install('with')
            self.assertEqual((done.returncode, done.stderr), (0, ''))
            for name in ('[', 'cat'):
                self.assertEqual((root / 'usr/libexec/breenix/bu' / name).read_text(), 'bu')


if __name__ == '__main__':
    unittest.main()
