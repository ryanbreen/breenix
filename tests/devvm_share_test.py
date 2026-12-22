"""Host checks for the dev VM's family share staging; no VM is started."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'scripts'))
import devvm  # noqa: E402
import devvm_share  # noqa: E402

GOOD = 'SOURCE=//files.example/family\nUSERNAME=family\nPASSWORD=p=ss word\n'


class DevVmShareTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dir = Path(temporary.name)

    def share(self, text, mode=0o600):
        path = self.dir / 'share'
        path.unlink(missing_ok=True)
        path.write_text(text)
        path.chmod(mode)
        return {'SHARE_FILE': str(path), 'OPERATOR_UID': '1000'}

    def test_share_file_renders_the_mount_for_the_operator_and_refuses_what_init_cannot_mount(self):
        self.assertIsNone(devvm_share.load({'OPERATOR_UID': '1000'}))
        files = devvm_share.load(self.share(GOOD))
        self.assertEqual(files[devvm_share.TABLE][0],
                         '//files.example/family /mnt/shared smb '
                         'credfile=/etc/breenix/shared.cred,port=445,uid=1000,gid=1000\n')
        self.assertEqual(files[devvm_share.CREDENTIALS], ('username=family\npassword=p=ss word\n', 0o600))
        self.assertIn('port=1445,', devvm_share.load(self.share(GOOD + 'PORT=1445\n'))[devvm_share.TABLE][0])
        for text, mode in ((GOOD, 0o644), (GOOD.replace('//files.example/family', '//files example/family'), 0o600),
                           (GOOD.replace('family\nUSER', 'fam,ily\nUSER'), 0o600),
                           (GOOD + 'PORT=0\n', 0o600), (GOOD + 'OTHER=1\n', 0o600),
                           (GOOD.replace('PASSWORD=p=ss word\n', ''), 0o600)):
            with self.subTest(text=text, mode=mode), self.assertRaises(ValueError) as caught:
                devvm_share.load(self.share(text, mode))
            self.assertNotIn('p=ss word', str(caught.exception))

    def test_staged_share_is_roots_with_a_private_credential_file(self):
        image = self.dir / 'system.img'
        mke2fs, = devvm.toolchain.require_e2fsprogs('mke2fs')
        subprocess.run([mke2fs, '-q', '-t', 'ext2', '-F', image, '8M'], check=True, capture_output=True)
        for path in ('/etc', '/etc/breenix'):
            devvm.debugfs(image, f'mkdir {path}', True)
        files = devvm_share.load(self.share(GOOD))
        devvm_share.stage(image, files, devvm.debugfs)
        for path, mode in (('/mnt', '0755'), ('/mnt/shared', '0755'), (devvm_share.TABLE, '0644'),
                           (devvm_share.CREDENTIALS, '0600')):
            stat = devvm.debugfs(image, f'stat {path}')
            self.assertIn(f'Mode:  {mode}', stat, path)
            self.assertRegex(stat, r'User:\s+0\s+Group:\s+0\b')
        self.assertEqual(devvm.debugfs(image, f'cat {devvm_share.CREDENTIALS}'), files[devvm_share.CREDENTIALS][0])
        # No staging scratch is left beside the image.
        self.assertEqual(sorted(os.listdir(self.dir)), ['share', 'system.img'])


if __name__ == '__main__':
    unittest.main()
