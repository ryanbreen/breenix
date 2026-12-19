"""Check the public command names, the shell, and the BusyBox corpus of an image."""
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
            names.extend('mkdir rmdir rm ln cat head tail wc tee truncate mktemp readlink realpath'.split())
            names.extend('cut paste comm expand unexpand fold nl tac rev'.split())
            names.extend('sort uniq tr shuf split'.split())
            names.extend('find xargs grep egrep fgrep'.split())
            names.extend('sed awk diff cmp patch'.split())
            names.extend('bc dc expr seq cksum md5sum sha1sum sha256sum sha512sum'.split())
            required = bins / 'required'
            names += ['true', 'false']
            required.write_text('\n'.join([*names, '[', 'sh', 'ash', 'vi']) + '\n')
            (bins / 'libc-busybox.links').write_bytes(required.read_bytes())
            (bins / 'libc-busybox.elf').write_bytes(b'original')
            for name in names:
                (bins / f'userland-{name}.elf').write_text(name)
            (bins / 'bracket.elf').write_text('bracket')
            (bins / 'psh.elf').write_text('psh')
            extra = 'gawk tput tset getconf join column hd xxd strings basenc base64 base32 dos2unix unix2dos getopt cal'.split()
            extra.extend('sha224sum sha384sum b2sum'.split())
            for name in extra:
                (bins / f'{name}.elf').write_text(name)
            subprocess.run(['sh', ROOT / 'scripts/install-libc-busybox.sh',
                            bins, required, root], check=True)
            (root / 'etc/breenix').mkdir(parents=True)
            (root / 'etc/passwd').touch()
            subprocess.run(['sh', ROOT / 'scripts/install-layout.sh', root, bins,
                            ROOT / 'libs/libbreenix/src/layout.tsv'], check=True,
                           env=dict(os.environ, BREENIX_EXT2_OWNERS=str(bins / 'owners')))
            corpus = root / 'usr/libexec/breenix/libc/bin'
            original = corpus / 'busybox'
            self.assertEqual(original.read_bytes(), b'original')
            # The corpus is the only directory with a BusyBox file. `vi` has no
            # userland ELF in this fixture, so an applet link would stay in /bin.
            strays = [path for path in root.rglob('*') if path.is_file()
                      and path.samefile(original) and path.parent != corpus]
            self.assertEqual(strays, [])
            for name in ('busybox', 'vi'):
                self.assertFalse(os.path.lexists(root / 'bin' / name))
            # A replaced psh is the new shell under each of its names.
            for name in ('sh', 'ash'):
                self.assertEqual(os.readlink(root / 'bin' / name), '../usr/bin/psh')
                self.assertEqual((root / 'bin' / name).read_text(), 'psh')
            for name in ('true', 'false'):
                self.assertEqual((root / 'sbin' / name).read_text(), name)
            for name in extra:
                self.assertEqual((root / 'usr/bin' / name).read_text(), name)
            self.assertTrue((root / 'usr/bin/sync').samefile(root / 'bin/sync'))
            for name in [*names, '[']:
                self.assertTrue(original.samefile(root / 'usr/libexec/breenix/libc/bin' / name))
                expected = 'bracket' if name == '[' else name
                self.assertEqual((root / 'bin' / name).read_text(), expected)


if __name__ == '__main__':
    unittest.main()
