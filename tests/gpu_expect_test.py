"""Check that the gallery can export the GPU and BreenGL visual descriptions."""
from contextlib import redirect_stdout
from hashlib import sha256
from io import StringIO
import json
from pathlib import Path
import runpy
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]


class GpuExpect(unittest.TestCase):
    def test_export_accepts_each_documented_checkpoint(self):
        exporter = runpy.run_path(str(ROOT / "tools/screen-gallery/export.py"))["export"]
        manifests = ROOT / "docs/suites"
        pixels = bytes([0, 0, 0, 255])
        digest = sha256(pixels).hexdigest()
        records = []
        expected = {}
        for suite in ("gpu", "breengel"):
            manifest = json.loads((manifests / f"{suite}.json").read_text())
            for category in manifest["categories"]:
                for case in category["cases"]:
                    name = f"{category['id']}/{case['id']}"
                    for checkpoint, key in (("intent", "expect"), ("end", "expectEnd")):
                        if key in case:
                            records.append((suite, name, checkpoint, digest, "1x1", "1x1"))
                            expected[suite, name, checkpoint] = case[key]
        self.assertTrue(any(key[2] == "intent" for key in expected))
        self.assertTrue(any(key[2] == "end" for key in expected))

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            serial = root / "serial"
            serial.write_text("".join(
                f"SUITE {suite} SCREEN {case} {checkpoint} sha256={digest} mode={mode} binding={binding}\n"
                for suite, case, checkpoint, digest, mode, binding in records
            ))
            args = SimpleNamespace(metal_boot=None, serial=serial, disk=root / "disk",
                                   boot_id="gallery-fixture", commit="a" * 40,
                                   cases=None, manifests=manifests, output=root / "output",
                                   refresh=False)
            first = records[0][:3]
            with patch.dict(exporter.__globals__, {"disk_records": lambda _: {
                digest: (first, "1x1", pixels)
            }}), redirect_stdout(StringIO()):
                exporter(args)
            exported = next(args.output.glob("*/manifest.json"))
            rows = json.loads(exported.read_text())["rows"]
            self.assertEqual(len(rows), len(expected))
            self.assertEqual({(row["suite"], row["case"], row["checkpoint"]): row["expect"]
                              for row in rows}, expected)


if __name__ == "__main__":
    unittest.main()
