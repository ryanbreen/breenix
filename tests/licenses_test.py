"""The license texts that an image and the SDK hold (scripts/licenses.py)."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'scripts'))
import licenses


class Licenses(unittest.TestCase):
    def test_each_font_has_the_text_that_the_notices_name(self):
        fonts = sorted(path.name for path in (ROOT / 'fonts').glob('*.ttf'))
        found = licenses.font_texts((ROOT / 'THIRD_PARTY_NOTICES').read_text(), [*fonts, 'New.ttf'])
        self.assertEqual(found.pop('New.ttf'), [])
        with tempfile.TemporaryDirectory() as directory:
            subprocess.run([ROOT / 'scripts/licenses.py', directory, '--sdk'], check=True)
            for font in fonts:
                with self.subTest(font):
                    self.assertTrue(found[font])
                    for text in found[font]:
                        self.assertEqual((Path(directory) / 'breenix' / text).read_bytes(), (ROOT / text).read_bytes())
            # The SDK holds no command.
            self.assertEqual({path.name for path in Path(directory).iterdir()}, {'breengel', 'breenix'})

    def test_an_older_wonderland_lacks_only_the_texts_of_data_that_it_lacks(self):
        with tempfile.TemporaryDirectory() as directory:
            tree = Path(directory)
            data = 'userland/crates/bu-http/data/LICENSE-MPL-2.0.txt'
            for name in set(licenses.WONDERLAND) - {data}:
                (tree / name).parent.mkdir(parents=True, exist_ok=True)
                (tree / name).write_text(name)
            self.assertEqual(set(licenses.wonderland(tree)), set(licenses.WONDERLAND) - {data})
            # The data without its text.
            (tree / data).parent.mkdir(parents=True)
            with self.assertRaisesRegex(SystemExit, data):
                licenses.wonderland(tree)


if __name__ == '__main__':
    unittest.main()
