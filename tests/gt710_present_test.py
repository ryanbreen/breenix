"""Exercise retained EVO state and presentation unwind at injected boundaries.

These host cases execute production slices; device pixels remain the metal
scorer's responsibility.
"""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tests'))
from gt710_gr_live_unwind_test import item


class Present(unittest.TestCase):
    def test_retained_state_and_console_restore(self):
        native = (ROOT / 'kernel/src/gpu/gk208/native.rs').read_text()
        gr = (ROOT / 'kernel/src/gpu/gk208/gr/mod.rs').read_text()
        handle = '\n'.join([
            '#[allow(dead_code)]',  # Other EVO fields are used by the runtime modeset path.
            item(native, 'pub struct Evo {'),
            item(native, 'pub struct FlipSnapshot {'),
            'impl Evo {\n' + item(native, '    pub fn flip(&mut self,') + '\n}',
        ])
        flip = item(native, '\nfn flip(')
        flow = item(gr, 'fn present_probe(').replace('super::native::', 'native::').replace('super::copy::', 'copy::').replace('super::hash(', 'hash(').replace('super::modeset::', 'modeset::')
        flow = item(gr, 'fn pixel_runs(') + '\n' + flow
        fixture = (ROOT / 'tests/fixtures/gt710_present.rs').read_text()
        text = (ROOT / 'kernel/src/gpu/text.rs').read_text()
        formatting = text[:text.index('pub(crate) struct Hex')]
        fixture = (fixture.replace('// FORMATTING', formatting)
                   .replace('// HANDLE', handle + '\n' + flip).replace('// FLOW', flow))
        channel = (ROOT / 'kernel/src/gpu/gk208/gr/channel.rs').read_text()
        readback = item(channel, '        pub(in crate::gk208::gr) fn readback(').replace('pub(in crate::gk208::gr)', 'pub(crate)')
        fixture = fixture.replace('// READBACK', readback)
        fixture = fixture.replace('const READBACK_BYTES:usize=65536;', next(line.strip() for line in channel.splitlines() if 'const READBACK_BYTES:' in line))
        self.assertIn('const REPORT_PAGES: usize = 1 + READBACK_BYTES / 4096;', channel)
        # The retained DMA allocation supplies the full report and readback prefix.
        # The primary channel's separate command suffix must not enter TARGET.
        start = channel.index('let dma = pages.as_ref().unwrap();')
        report = channel[start:channel.index('if id == 0 {', start)]
        self.assertIn('dma_pages.extend((0..REPORT_PAGES).map(|i| dma.address(i)));', report)
        self.assertIn('TARGET,\n                    &dma_pages,', report)
        # The takeover returns its final cursor, rather than a fresh channel.
        takeover = item(native, 'pub(super) fn takeover(')
        self.assertIn('Result<(ConsoleSurface, Evo)', takeover)
        self.assertIn('Ok((console, Evo {', takeover)
        self.assertIn('push: evo, put, notifier', takeover)
        self.assertIn('flip(regs,total,evo,put,notifier,head,', takeover)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            (path / 'present.rs').write_text(fixture)
            priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
            subprocess.run(priority + ['rustc', '--edition=2021', '--test', '-Dwarnings', str(path / 'present.rs'), '-o', str(path / 'present')], check=True, cwd=ROOT)
            result = subprocess.run([str(path / 'present'), '--nocapture'], check=True, capture_output=True, text=True)
            print(result.stdout)


if __name__ == '__main__':
    unittest.main()
