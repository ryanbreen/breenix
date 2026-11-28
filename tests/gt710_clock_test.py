# /*
#  * Copyright 2012 Red Hat Inc.
#  * Copyright 2013 Red Hat Inc.
#  * Copyright 2014 Martin Peres
#  *
#  * Permission is hereby granted, free of charge, to any person obtaining a
#  * copy of this software and associated documentation files (the "Software"),
#  * to deal in the Software without restriction, including without limitation
#  * the rights to use, copy, modify, merge, publish, distribute, sublicense,
#  * and/or sell copies of the Software, and to permit persons to whom the
#  * Software is furnished to do so, subject to the following conditions:
#  *
#  * The above copyright notice and this permission notice shall be included in
#  * all copies or substantial portions of the Software.
# claim-lint:ok: MIT license condition; source paths in docs/gui/gt710-clock-record.md.
#  *
#  * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
#  * IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
#  * FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL
#  * THE COPYRIGHT HOLDER(S) OR AUTHOR(S) BE LIABLE FOR ANY CLAIM, DAMAGES OR
#  * OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE,
#  * ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
#  * OTHER DEALINGS IN THE SOFTWARE.
#  *
#  * Authors: Ben Skeggs
#  */
# Adapted vectors from MIT nouveau clk/gk104.c, therm/g84.c, fuse/gf100.c
# and engine/device/base.c at Linux v6.8; see THIRD_PARTY_NOTICES.
"""Fixed words exercise the production read-only GK104 clock/thermal decoder."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class ClockDecoder(unittest.TestCase):
    def test_decoder_and_runtime_exports(self):
        import json
        from gt710_clock_report_test import API, anchor
        from gt710_vbios_perf_test import synthetic_rom

        priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            rom = path / 'synthetic.rom'
            rom.write_bytes(synthetic_rom())
            binary = path / 'clock'
            # Enable only the production module's bare-metal cfg in this
            # fixture. The host executable supplies an aligned, ordinary RAM
            # buffer for its read-only BAR accesses and uses the host stdlib.
            subprocess.run(priority + [
                'rustc', '--edition=2021', '-Dwarnings',
                '-Aexplicit_builtin_cfgs_in_flags', '--cfg', 'target_os="none"',
                str(ROOT / 'tools/gpu-host-tests/fixtures/gk208_clock.rs'),
                '-o', str(binary),
            ], check=True)
            lines = subprocess.check_output([str(binary), str(rom)], text=True).splitlines()
        self.assertEqual(len(lines),4)
        for phase, row, digest in [('startup',lines[0],lines[1]),('final',lines[2],lines[3])]:
            self.assertEqual(digest+'\n',anchor(row))
            data = API['clock_record'](json.loads(row.split(' ',1)[1]))
            self.assertEqual(data['phase'],phase)
            self.assertEqual(data['temperature_c']['value'],47)
            self.assertEqual(data['performance']['levels'][1]['core_khz'],405000)
            self.assertEqual(data['performance']['current'],dict(pstate=None,status='unmatched-clocks'))


if __name__ == '__main__': unittest.main()
