"""No machine trusts the authorities whose private keys are in our tests."""
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'scripts'))
import test_authorities


class TrustedCertificates(unittest.TestCase):
    def test_the_list_of_every_image_has_none_of_them(self):
        with tempfile.TemporaryDirectory() as tmp:
            subprocess.run([sys.executable, ROOT / 'scripts/ca-certificates.py', tmp], check=True)
            real = list(test_authorities.certificates((Path(tmp) / 'ca-certificates.crt').read_bytes()))
        self.assertGreater(len(real), 100)
        test_authorities.refuse('list', real)

        own = [made for name in ('chain', 'site', 'keys')
               for made in test_authorities.certificates((test_authorities.FIXTURES / f'{name}.pem').read_bytes())]
        # What fixture.rs makes has another name each time, and always this key.
        whole = real[0]
        key = test_authorities.public_key(whole)
        head = bytes.fromhex('3059301306072a8648ce3d020106082a8648ce3d030107034200')
        generator = head + test_authorities.P256_GENERATOR
        signed = [w for w, _ in test_authorities.fields(next(test_authorities.fields(
            next(test_authorities.fields(whole))[1]))[1])]
        body = b''.join(generator if part == key else part for part in signed)
        sequence = lambda content: b'\x30\x82' + len(content).to_bytes(2, 'big') + content
        own.append(sequence(sequence(body)))
        for certificate in own:
            with self.assertRaisesRegex(ValueError, 'list: trusts a certificate of our tests'):
                test_authorities.refuse('list', [*real, certificate])

    @unittest.skipUnless(shutil.which('mke2fs'), 'needs e2fsprogs')
    def test_an_image_is_checked_wherever_its_lists_are(self):
        with tempfile.TemporaryDirectory() as tmp:
            tree, image, table = Path(tmp) / 'tree', Path(tmp) / 'image', Path(tmp) / 'table'
            (tree / 'etc/ssl/certs').mkdir(parents=True)
            for name in ('passwd', 'group', 'shadow'):
                (tree / 'etc' / name).write_text('root:x:0\n')
            table.write_text('')
            check = [sys.executable, ROOT / 'scripts/check-layout.py', image, '--table', table]
            for name, status in (('none', 0), ('chain', 1)):
                if name != 'none':
                    shutil.copy(test_authorities.FIXTURES / f'{name}.pem', tree / 'etc/ssl/certs/local.crt')
                image.unlink(missing_ok=True)
                subprocess.run(['mke2fs', '-q', '-t', 'ext2', '-d', tree, image, '4096'], check=True)
                done = subprocess.run(check, text=True, capture_output=True)
                self.assertEqual(done.returncode, status, done.stderr)
            self.assertIn('/etc/ssl/certs/local.crt: trusts a certificate of our tests', done.stderr)


if __name__ == '__main__':
    unittest.main()
