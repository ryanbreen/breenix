#!/usr/bin/env python3
"""The pointer's extent follows every display mode change.

Tablet positions are scaled onto `input::pointer::screen()`. When a display owner changed
the mode, the kernel kept the old extent, so after a 2560x1600 -> 1280x800 change a host
pointer placed at x 1240 landed at x 1279 (the window-manager suite's desktop-scale-1 case
timed out waiting for it). Every place that sets the current mode must go through
`publish_mode`, which also publishes the extent.
"""
import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
DISPLAY = ROOT / 'kernel/src/gpu/display.rs'


def function_body(source, name):
    start = source.index(f'fn {name}(')
    open_at = source.index('{', start)
    depth = 0
    for at in range(open_at, len(source)):
        depth += {'{': 1, '}': -1}.get(source[at], 0)
        if depth == 0:
            return source[open_at:at + 1]
    raise AssertionError(f'{name} has no closing brace')


class PointerExtentTest(unittest.TestCase):
    def test_mode_changes_publish_the_pointer_extent(self):
        source = DISPLAY.read_text(encoding='utf-8')
        publish = function_body(source, 'publish_mode')
        self.assertIn('c.display.mode = mode;', publish)
        self.assertIn('set_screen(m.width, m.height)', publish)
        outside = source.replace(publish, '')
        stray = [line.strip() for line in outside.splitlines()
                 if re.search(r'\bdisplay\.mode\s*=[^=]', line)]
        self.assertEqual(stray, [], 'a mode change that leaves the pointer extent behind')
        for name in ('activate_mode', 'set_mode'):
            self.assertIn('publish_mode(c, ', function_body(source, name), name)


if __name__ == '__main__':
    unittest.main()
