#!/usr/bin/env python3
"""rustc_port.py --stage-hosted stages the pinned K5 compiler and driver without the link maps.

The two link maps are diagnostics a run does not need (DEV-309(6)): nothing staged into a guest
image reads them. A K5 cache without them stages; a map that is present must still match its pin.
"""
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'scripts/rust-host'))
import rustc_port  # noqa: E402

DRIVER = 'librustc_driver-0123abcd.so'


def digest(data):
    return hashlib.sha256(data).hexdigest()


class StageHosted(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.temp = Path(temp.name)
        self.cache = self.temp / 'k5-aarch64-pgo'
        for relative, data in (('hosted/bin/rustc', b'compiler'), (f'hosted/lib/{DRIVER}', b'driver')):
            (self.cache / relative).parent.mkdir(parents=True, exist_ok=True)
            (self.cache / relative).write_bytes(data)
        records = self.temp / 'k5'
        records.mkdir()
        (records / 'aarch64.json').write_text(json.dumps({
            'hosted_rustc_sha256': digest(b'compiler'),
            'hosted_driver_sha256': digest(b'driver'),
            'hosted_link': {'driver': DRIVER, 'maps_sha256': {
                'rustc.map': digest(b'compiler map'), f'{DRIVER}.map': digest(b'driver map')}},
        }))
        patch = mock.patch.object(rustc_port, 'K5', records)
        patch.start()
        self.addCleanup(patch.stop)
        self.stage = self.temp / 'stage'

    def test_a_cache_without_its_link_maps_stages_the_pinned_binaries(self):
        # A map staged by an earlier run is not left beside the new binaries.
        self.stage.mkdir()
        (self.stage / f'{DRIVER}.map').write_bytes(b'stale')
        rustc_port.stage_hosted(self.cache, self.stage, 'aarch64')
        self.assertEqual(sorted(path.name for path in self.stage.iterdir()), [DRIVER, 'rustc'])
        self.assertEqual((self.stage / 'rustc').read_bytes(), b'compiler')

    def test_a_present_map_must_match_its_pin(self):
        (self.cache / 'hosted/maps').mkdir()
        (self.cache / 'hosted/maps/rustc.map').write_bytes(b'another map')
        with self.assertRaisesRegex(ValueError, 'rustc.map: SHA-256 differs'):
            rustc_port.stage_hosted(self.cache, self.stage, 'aarch64')
        (self.cache / 'hosted/maps/rustc.map').write_bytes(b'compiler map')
        rustc_port.stage_hosted(self.cache, self.stage, 'aarch64')
        self.assertEqual(sorted(path.name for path in self.stage.iterdir()), [DRIVER, 'rustc', 'rustc.map'])


if __name__ == '__main__':
    unittest.main()
