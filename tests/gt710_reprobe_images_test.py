"""Retain reprobe failure bytes rather than referring to different startup bytes."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import hashlib
import json

ROOT = Path(__file__).resolve().parents[1]


class ReprobeImages(unittest.TestCase):
    def test_failed_and_inexact_reprobes_keep_their_actual_images(self):
        source = (ROOT / 'kernel/src/gpu/gk208/caps/executable.rs').read_text()
        images = source[source.index('        let phase = if epoch.is_some()'):source.index('        let digest = sha256(row.as_bytes())')]
        fixture = r'''
extern crate alloc;
use core::fmt::{self, Write};
#[allow(dead_code)] // The included modules also expose other formatting/hash APIs.
#[path="@ROOT@/kernel/src/gpu/text.rs"] mod text;
#[allow(dead_code)]
#[path="@ROOT@/libs/libbreenix/src/crypto/sha256.rs"] pub mod sha256;
mod block { pub mod install { pub use crate::sha256; } }
use text::{Hex, Text};
const W: u32 = 2;
const H: u32 = 1;
fn main() -> Result<(), &'static str> {
    let id = 3;
    for epoch in [None, Some(18)] {
        let expected = &[0x11u8, 0x22][..];
        for (completed, first, second) in [(true, expected, expected), (false, &[][..], &[][..]),
                                          (true, &[0x11, 0x23][..], expected)] {
            let error = if completed { "" } else { "readback failed" };
IMAGES
            println!("{row}");
        }
    }
    Ok(())
}
'''.replace('@ROOT@', str(ROOT)).replace('IMAGES', images)
        priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            (p / 'images.rs').write_text(fixture)
            subprocess.run(priority + ['rustc', '--edition=2021', '-Dwarnings', str(p / 'images.rs'),
                                      '-o', str(p / 'images')], check=True)
            output = subprocess.check_output([str(p / 'images')], text=True)
        rows = [json.loads(line) for line in output.splitlines()]
        self.assertEqual(len(rows), 6)
        expected = b'\x11\x22'
        for index, row in enumerate(rows):
            reprobe = index >= 3
            case = index % 3
            self.assertEqual(row['phase'], 'caps-reprobe' if reprobe else 'caps-probe')
            self.assertEqual(row.get('epoch'), 18 if reprobe else None)
            self.assertEqual(row['completed'], case != 1)
            self.assertEqual(row['exact'], case == 0)
            if reprobe and case == 0:
                self.assertNotIn('first', row)
                self.assertNotIn('second', row)
                for key in ('first_sha256', 'second_sha256'):
                    self.assertEqual(row[key], hashlib.sha256(expected).hexdigest())
            else:
                first, second = [(expected, expected), (b'', b''), (b'\x11\x23', expected)][case]
                self.assertEqual((row['first'], row['second']), (first.hex(), second.hex()))
                self.assertNotIn('first_sha256', row)
                self.assertNotIn('second_sha256', row)


if __name__ == '__main__':
    unittest.main()
