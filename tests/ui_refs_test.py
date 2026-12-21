#!/usr/bin/env python3
"""scripts/ui-refs accepts a recording only when both reference cases pass in one look."""
import importlib.machinery
import importlib.util
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
loader = importlib.machinery.SourceFileLoader('ui_refs', str(ROOT / 'scripts/ui-refs'))
spec = importlib.util.spec_from_loader('ui_refs', loader)
refs = importlib.util.module_from_spec(spec)
loader.exec_module(refs)


def serial(look1='current', look2='current', result2='PASS ms=900', picture2=True):
    lines = ['SUITE window-manager START cases=2 only=reference']
    for case, look, result, picture in (('desktop-scale-1', look1, 'PASS ms=800', True),
                                        ('desktop-scale-2', look2, result2, picture2)):
        lines.append(f'SUITE window-manager CASE reference/{case} {result}')
        if look:
            lines.append(f'SUITE window-manager VALUE reference/{case} look-{look}=1bool')
        if picture:
            lines.append(f'SUITE window-manager SCREEN reference/{case} end sha256={"a" * 64} '
                         'mode=2560x1600 binding=2560x1600')
    return '\n'.join(lines) + '\n'


class UiRefsTest(unittest.TestCase):
    def test_both_cases_in_one_look(self):
        self.assertEqual(refs.verdict(serial()), 'current')
        self.assertEqual(refs.verdict(serial('alt', 'alt')), 'alt')

    def test_refusals(self):
        for text, reason in ((serial(result2='FAIL ms=900 msg=no mode'), 'did not pass'),
                             (serial(look2='alt'), 'one look'),
                             (serial(look2=None), 'one look'),
                             (serial(picture2=False), 'no end picture')):
            with self.subTest(reason=reason), self.assertRaisesRegex(ValueError, reason):
                refs.verdict(text)


if __name__ == '__main__':
    unittest.main()
