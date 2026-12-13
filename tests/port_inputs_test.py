"""Host port staging with retained inputs and a fresh target directory."""

import hashlib
import importlib.util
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

    def test_x1_rejects_cargo_checkout_at_wrong_commit(self):
        pins = {}
        for arch in port_inputs.ARCHES:
            cache = self.cache / f"x1-{arch}"
            (cache / f"{arch}-breenix-hosted").mkdir(parents=True)
            messages = cache / "cargo.jsonl"
            messages.write_text("{}\n")
            pins[arch] = {"cargo_messages": port_inputs.digest(messages), "zlib_rs": {}}
            self.record(f"k7/{arch}.json", {"cargo_commit": "0" * 40})
        self.record("k7/python-inputs.json", {"x1": pins})
        os.environ["BREENIX_K7_CARGO_SOURCE"] = str(port_inputs.ROOT)
        registry = self.cache / "x1-cargo/cargo-home"
        registry.mkdir(parents=True)
        sysroot = self.cache / "k6/sysroot"
        sysroot.mkdir(parents=True)
        k6 = {key: str(sysroot.parent) for key in ("BREENIX_K6_FIXTURE", "BREENIX_K6_AARCH64_FIXTURE")}
        with patch.object(port_inputs, "load_stage", return_value=k6), patch.object(port_inputs, "userspace"):
            with self.assertRaisesRegex(ValueError, "Cargo checkout.*pinned commit"):
                port_inputs.stage_x1()

    def test_stages_pins_from_verified_backup_copies(self):
        seed = b"pinned standard library"
        sha256 = hashlib.sha256(seed).hexdigest()
        self.record("k5/x86_64-rebuild.json", {
            "seed_capture": {"command": "build the seed"},
            "inputs_sha256": {"seed/libstd.rlib": sha256},
        })
        expected = {Path("k5-x86_64/seed/libstd.rlib"): seed}
        x1 = {}
        for arch in port_inputs.ARCHES:
            cargo, link_map, messages, zlib = (
                f"{arch} {name}".encode() for name in ("cargo", "map", "messages", "zlib")
            )
            archive = "release/deps/libzlib_rs.rlib"
            self.record(f"k7/{arch}.json", {
                "cargo_sha256": hashlib.sha256(cargo).hexdigest(),
                "map_sha256": hashlib.sha256(link_map).hexdigest(),
            })
            x1[arch] = {
                "cargo_messages": hashlib.sha256(messages).hexdigest(),
                "zlib_rs": {archive: hashlib.sha256(zlib).hexdigest()},
            }
            expected.update({
                Path(f"k7/{arch}/bin/cargo"): cargo,
                Path(f"k7/{arch}/maps/cargo.map"): link_map,
                Path(f"x1-{arch}/cargo.jsonl"): messages,
                Path(f"x1-{arch}/{arch}-breenix-hosted") / archive: zlib,
            })
        self.record("k7/python-inputs.json", {"x1": x1})
        self.store.mkdir()
        with patch.object(port_inputs, "PINNED_INPUTS", self.store):
            with self.assertRaises(ValueError) as missing:
                port_inputs.stage_pinned_build_inputs()
            for relative, data in expected.items():
                self.assertIn(f"{relative}: missing port input:", str(missing.exception))
                (self.store / hashlib.sha256(data).hexdigest()).write_bytes(data)
            port_inputs.stage_pinned_build_inputs()
            for relative, data in expected.items():
                staged = self.stages / "pinned-build-inputs" / relative
                self.assertEqual(staged.read_bytes(), data)
                self.assertEqual(staged.resolve(), self.store / hashlib.sha256(data).hexdigest())
            (self.store / sha256).write_bytes(b"different bytes at the pinned name")
            with self.assertRaisesRegex(ValueError, "SHA-256 differs"):
                port_inputs.stage_pinned_build_inputs()


    def test_directory_input_is_one_flat_archive(self):
        tree = self.stages.parent / "tree"
        (tree / "bin").mkdir(parents=True)
        (tree / "lib/include").mkdir(parents=True)
        (tree / "bin/tool").write_bytes(b"tool")
        (tree / "bin/tool").chmod(0o755)
        (tree / "lib/include/a.h").write_bytes(b"header")
        with patch.object(port_inputs, "PINNED_INPUTS", self.store):
            first = port_inputs.store_tree(tree)
            os.utime(tree / "lib/include/a.h", (1, 1))
            (tree / "bin/tool").chmod(0o750)
            self.assertEqual(port_inputs.store_tree(tree), first)
            self.assertEqual(sorted(path.name for path in self.store.iterdir()), [first])
            self.assertTrue((self.store / first).is_file())
            staged = port_inputs.extract_input(first, self.stages / "inputs" / first)
        self.assertEqual((staged / "bin/tool").read_bytes(), b"tool")
        self.assertTrue(os.access(staged / "bin/tool", os.X_OK))
        self.assertEqual((staged / "lib/include/a.h").read_bytes(), b"header")

    def test_pin_mismatch_names_the_repin_command(self):
        pin, other = "a" * 64, "b" * 64
        self.record("host-fixtures.json", {"rust-interop": {"sha256": pin}})
        self.assertEqual(port_inputs.require_pin("rust-interop", "sha256", pin), pin)
        with self.assertRaises(ValueError) as mismatch:
            port_inputs.require_pin("rust-interop", "sha256", other)
        self.assertIn(other, str(mismatch.exception))
        self.assertIn("host-check.py repin-host-fixture rust-interop", str(mismatch.exception))


    def test_missing_linux_receipt_names_the_rig_command(self):
        spec = importlib.util.spec_from_file_location(
            "toolchain_host_check", port_inputs.ROOT / "toolchain/tests/host-check.py")
        host_check = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(host_check)
        for receipt in (None, {"head": "0" * 40, "system": "Linux/aarch64", "image_sha256": "", "status": 0}):
            if receipt:
                self.stages.mkdir(parents=True, exist_ok=True)
                (self.stages / "linux-dev.json").write_text(json.dumps(receipt))
            with self.assertRaises((FileNotFoundError, ValueError)) as missing:
                host_check.staged_linux_dev()
            self.assertIn("deploy-lock.sh run breenix-bench-sitting -- "
                          "scripts/bench-qemu-arm64.sh linux-host-check", str(missing.exception))


class PinnedBuildInputsTest(unittest.TestCase):
    def test_records_have_backup_copies(self):
        for relative, sha256 in port_inputs.pinned_build_inputs():
            with self.subTest(input=str(relative), sha256=sha256):
                port_inputs.store_input(sha256)
        for name, sha256 in port_inputs.host_fixture_pins():
            with self.subTest(input=name, sha256=sha256):
                port_inputs.store_input(sha256)


if __name__ == "__main__":
    unittest.main()
