"""bump-versions.py's rule for btest, which embeds setfont's fonts, against btest's source.

btest is Breenix's guest test runner, so this check stays in Breenix (DEV-601(2)): Wonderland
keeps a copy of bump-versions.py and its test, and has no btest to read.
"""

from pathlib import Path
import re
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
from bump_versions_test import SCRIPT, Tree  # noqa: E402


class BtestFontTest(Tree):
    def test_a_font_embedded_in_btest_raises_btest(self):
        source = (SCRIPT.parents[1] / "userland/btest/src/display.rs").read_text()
        fonts = re.findall(r'include_bytes!\("\.\./\.\./(setfont/[^"]+)"\)', source)
        self.assertEqual(len(fonts), 2)
        root = self.root / "userland/Cargo.toml"
        root.write_text(root.read_text().replace('"one"', '"one", "btest", "setfont"'))
        self.package("userland/btest", "main")
        self.package("userland/setfont", "main")
        self.cargo("update", "--workspace", "--offline")
        base = self.commit()
        for font in fonts:
            self.write(f"userland/{font}", "new glyphs")
        self.commit()
        paths = " ".join(sorted(f"userland/{font}" for font in fonts))
        self.assertEqual(self.rows(base), [
            [name, "0.1.0", "0.1.1", paths] for name in ("btest", "setfont")])


if __name__ == "__main__":
    unittest.main()
