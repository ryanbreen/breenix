#!/usr/bin/env python3
import json
import runpy
import tempfile
import unittest
from pathlib import Path

from PIL import Image

SCRIPT = Path(__file__).resolve().parents[1] / 'scripts/screens/gt710-candidates.py'


class CandidateComparisonTest(unittest.TestCase):
    def test_incomplete_capture_cannot_supply_candidates(self):
        write = runpy.run_path(str(SCRIPT))['write_manifest']
        sha = 'a' * 40
        run = dict(platform='metal', arch='x86_64', suite='gpu', mode='suite', kind='boot',
                   evidenceEligible=True, toolsCommit=sha, commit=sha,
                   build=dict(commit=sha, profile='production', features=[]))
        with tempfile.TemporaryDirectory() as tmp:
            boot = Path(tmp)
            for name, value in [('serial.txt', ''), ('run.json', json.dumps(run)), ('dirty', '0'),
                                ('commit', sha), ('ended', '1')]:
                (boot / name).write_text(value)
            for event in ('console-gap', 'console-gap-start', 'console-gap-end', 'capture-incomplete'):
                (boot / 'events.jsonl').write_text(json.dumps(dict(event=event)))
                with self.subTest(event=event), self.assertRaisesRegex(ValueError, 'console gaps'):
                    write(boot, [], boot / 'output')

    def test_native_page_counts_pixels_beyond_the_arm64_source(self):
        api = runpy.run_path(str(SCRIPT))
        reference = Image.new('RGB', (64, 32), (20, 30, 40))
        page = dict(border=(2, 2, 70, 70), tiles=[((4, 4, 64, 64), (0, 0, 64, 64))])
        projected = api['render_intent_page'](reference, (72, 72), page)
        self.assertEqual(projected.getpixel((4, 35)), (20, 30, 40, 255))
        self.assertEqual(projected.getpixel((4, 36))[3], 0)
        mask = api['difference_mask'](projected.convert('RGB'), projected)
        self.assertEqual(mask.histogram()[255], 64 * 32)

    def test_native_regions_include_pixels_outside_the_other_mode(self):
        api = runpy.run_path(str(SCRIPT))
        compare = api['compare']
        screen_record = runpy.run_path(str(SCRIPT.parents[1] / 'screen-verdict.py'))['RECORD']
        foreign_error = 'SUITE gpu SCREEN present/mode-change-content intent error=intent-present'
        captured = 'SUITE gpu SCREEN textures/copy-region end sha256=' + '0' * 64 + ' mode=2x2 binding=2x2'
        serial = f'{foreign_error}\n{captured}\n'
        self.assertEqual(api['picture_serial'](serial, {'textures/copy-region'}, screen_record),
                         (captured + '\n', [foreign_error]))
        with self.assertRaisesRegex(ValueError, 'intent-present'):
            api['picture_serial'](serial, {'present/mode-change-content'}, screen_record)

        reference = Image.new('RGB', (800, 4), (20, 30, 40))
        candidate = reference.crop((0, 0, 800, 3))
        # Same luminance is still a change when the color channels differ.
        candidate.putpixel((3, 0), (21, 30, 39))
        candidate.putpixel((4, 1), (21, 30, 39))

        with tempfile.TemporaryDirectory() as temp:
            prefix = Path(temp) / 'checkpoint'
            result = compare(candidate, reference, prefix)
            self.assertFalse(result['identical'])
            self.assertEqual(result['differing_pixels'], 802)
            self.assertEqual([r['bbox'] for r in result['regions']],
                             [(3, 0, 4, 1), (4, 1, 5, 2), (0, 3, 800, 4)])
            crops = result['regions'][2]['crops']
            self.assertEqual([c['bbox'] for c in crops],
                             [(0, 3, 784, 4), (784, 3, 800, 4)])
            with Image.open(crops[0]['png']) as crop:
                self.assertEqual(crop.size, (1568, 1))
                self.assertEqual(crop.getpixel((783, 0))[3], 0)
                self.assertEqual(crop.getpixel((784, 0)), (20, 30, 40, 255))
            self.assertEqual(compare(reference, reference, prefix),
                             dict(identical=True, differing_pixels=0, regions=[]))

            # The last page has three source tiles and an empty fourth slot.
            full = Image.new('RGB', (96, 160), (20, 30, 40))
            full.putpixel((64, 128), (60, 70, 80))
            layout = api['INTENT']['plans'](full.size, (80, 80))
            page = api['render_intent_page'](full, (80, 80), layout[3]).convert('RGB')
            self.assertEqual(page.size, (80, 80))
            self.assertEqual(page.getpixel((8, 40)), (60, 70, 80))
            self.assertEqual(page.getpixel((40, 40)), (12, 19, 31))
            self.assertEqual(page.getpixel((6, 6)), (255, 255, 255))
            self.assertEqual(page.getpixel((0, 0)), (90, 90, 90))


if __name__ == '__main__':
    unittest.main()
