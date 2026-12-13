"""Host port staging with retained inputs and a fresh target directory."""

import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "toolchain/tests"))
import port_inputs


class DurablePortInputsTest(unittest.TestCase):
    def setUp(self):
        temp = self.enterContext(tempfile.TemporaryDirectory())
        root = Path(temp).resolve()
        self.cache = root / "cache" / "host-checks"
        self.stages = root / "target" / "host-checks" / "toolchain-port"
        self.records = root / "records"
        self.store = root / "pinned-inputs"
        self.enterContext(patch.dict(os.environ, {}, clear=True))
        self.enterContext(patch.multiple(port_inputs, CACHE=self.cache.parent,
                                         STAGES=self.stages, RECORDS=self.records))

    def record(self, relative, value):
        path = self.records / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(value))

    def link_set(self, name, receipt):
        driver = "librustc_driver.so"
        files = {}
        for relative in ("bin/rustc", "lib/libc.so", f"lib/{driver}",
                         "maps/rustc.map", f"maps/{driver}.map"):
            path = self.cache / name / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            data = f"{name}/{relative}".encode()
            path.write_bytes(data)
            files[relative] = hashlib.sha256(data).hexdigest()
        self.record(receipt, {"driver": driver, "builds_sha256": {"one": files, "two": files}})
        return files["lib/libc.so"]

    def test_stages_link_sets_from_cache_with_empty_target(self):
        for arch in port_inputs.ARCHES:
            self.link_set(f"k5-{arch}", f"k5/{arch}-rebuild.json")
            libc = self.link_set(f"x2-{arch}", f"x2-{arch}-rebuild.json")
            historic = "x2.json" if arch == "x86_64" else f"x2-{arch}.json"
            self.record(historic, {"artifacts": {"libc": {"sha256": libc}}})

        self.assertFalse(self.stages.exists())
        staged = port_inputs.stage_k5()
        for arch in port_inputs.ARCHES:
            staged.update(port_inputs.stage_x2(arch))
            self.assertEqual(staged[f"BREENIX_K5_HOSTED_{arch.upper()}"].resolve(),
                             self.cache / f"k5-{arch}")
            self.assertEqual(staged[port_inputs.x2_key(arch)].resolve(),
                             self.cache / f"x2-{arch}")

    def test_corrupt_cached_map_is_rejected(self):
        self.link_set("x2-x86_64", "x2-x86_64-rebuild.json")
        path = self.cache / "x2-x86_64"
        libc = port_inputs.digest(path / "lib/libc.so")
        self.record("x2.json", {"artifacts": {"libc": {"sha256": libc}}})
        (path / "maps/rustc.map").write_bytes(b"corrupt map")
        with self.assertRaisesRegex(ValueError, "SHA-256 differs"):
            port_inputs.stage_x2("x86_64")

    def test_stages_seed_from_verified_backup_copy(self):
        seed = b"pinned standard library"
        sha256 = hashlib.sha256(seed).hexdigest()
        self.record("k5/x86_64-rebuild.json", {
            "seed_capture": {"command": "build the seed"},
            "inputs_sha256": {"seed/libstd.rlib": sha256},
        })
        archived = self.store / sha256
        self.store.mkdir()
        with patch.object(port_inputs, "PINNED_INPUTS", self.store):
            with self.assertRaisesRegex(ValueError, rf"missing port input: .*{sha256}"):
                port_inputs.stage_pinned_build_inputs()
            archived.write_bytes(seed)
            port_inputs.stage_pinned_build_inputs()
            staged = self.stages / "pinned-build-inputs/k5-x86_64/seed/libstd.rlib"
            self.assertEqual(staged.read_bytes(), seed)
            self.assertEqual(staged.resolve(), archived)
            archived.write_bytes(b"different bytes at the pinned name")
            with self.assertRaisesRegex(ValueError, "SHA-256 differs"):
                port_inputs.stage_pinned_build_inputs()


class PinnedBuildInputsTest(unittest.TestCase):
    def test_records_have_backup_copies(self):
        for relative, sha256 in port_inputs.pinned_build_inputs():
            with self.subTest(input=str(relative), sha256=sha256):
                port_inputs.pinned_build_input(sha256)


if __name__ == "__main__":
    unittest.main()
