"""Execute the native submit encoder selected by production with a payload budget."""
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
PRIORITY = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []


class CoverageCost(unittest.TestCase):
    def test_encoded_stream_cost(self):
        source = (ROOT / 'tests/gt710_coverage_cost_test.rs').read_text()
        source = source.replace('../kernel/', str(ROOT / 'kernel') + '/')
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            (p / 'check.rs').write_text(source)
            subprocess.run(PRIORITY + ['rustc', '--edition=2021', '-Dwarnings', '--cfg', 'feature="alloc"',
                '--crate-name', 'gpu_abi', '--crate-type', 'rlib', str(ROOT / 'libs/gpu-abi/src/lib.rs'),
                '-o', str(p / 'libgpu_abi.rlib')], check=True)
            subprocess.run(PRIORITY + ['rustc', '--edition=2021', '-Dwarnings', '--test',
                '--extern', f'gpu_abi={p / "libgpu_abi.rlib"}', str(p / 'check.rs'), '-o', str(p / 'check')], check=True)
            subprocess.run([str(p / 'check'), '--test-threads=1', '--nocapture'], check=True)

    def test_execution_cost_records_only_finished_work(self):
        source = ROOT / 'tools/gpu-host-tests/fixtures/gk208_execution_cost.rs'
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            subprocess.run(PRIORITY + ['rustc', '--edition=2021', '-Dwarnings', '--crate-name', 'gpu_abi',
                '--crate-type', 'rlib', str(ROOT / 'libs/gpu-abi/src/lib.rs'), '-o', str(p / 'libgpu_abi.rlib')], check=True)
            subprocess.run(PRIORITY + ['rustc', '--edition=2021', '-Dwarnings',
                '-Aexplicit_builtin_cfgs_in_flags', '--cfg', 'target_os="none"',
                '--extern', f'gpu_abi={p / "libgpu_abi.rlib"}', str(source), '-o', str(p / 'runtime')], check=True)
            subprocess.run([str(p / 'runtime')], check=True)

    def test_compact_producer_round_trip_and_refusals(self):
        import hashlib
        import json
        import runpy
        harness = ROOT / 'tools/gpu-host-tests/fixtures/gk208_heap_capture.rs'
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            subprocess.run(PRIORITY + ['rustc', '--edition=2021', '-Dwarnings', '--crate-name', 'gpu_abi',
                '--cfg', 'feature="alloc"', '--crate-type', 'rlib', str(ROOT / 'libs/gpu-abi/src/lib.rs'),
                '-o', str(p / 'libgpu_abi.rlib')], check=True)
            subprocess.run(PRIORITY + ['rustc', '--edition=2021', '-Dwarnings', '--extern',
                f'gpu_abi={p / "libgpu_abi.rlib"}', str(harness), '-o', str(p / 'producer')], check=True)
            body = subprocess.check_output([str(p / 'producer')])
            api = runpy.run_path(str(ROOT / 'scripts/metal/gt710-suite'))
            names = re.findall(r'"([^"\n]+)"', (ROOT / 'libs/gpu-abi/src/heap_trace.rs').read_text().split('pub const NAMES:',1)[1].split('];',1)[0])
            startup = b'GT710_PIX 0 1:ff003039\n'
            def score(data, forged=False):
                digest=hashlib.sha256(data).hexdigest()
                serial=('GT710_MODE {"schema":1}\n'
                    +f'GT710_BULK {len(startup)} {hashlib.sha256(startup).hexdigest()}\n'
                    +'SUITE gpu START total=1\nSUITE gpu CASE performance/coverage-throughput PASS ms=1\n'
                    +'SUITE gpu DONE passed=1 failed=0 skipped=0 total=1\n'
                    +'SUITE gpu MEMORY reclaimed=PASS free_before=100 free_after=100 allowance=48\n'
                    +f'GT710_CASE_HEAP_BULK {len(data)} {digest}\n'
                    +f'GT710_FINAL_BULK {len(data)} {digest}\nSUITE_SEQUENCE READY gpu\n')
                (p/'serial.txt').write_text(serial);(p/'gt710-pixels.rle').write_bytes(startup)
                (p/'gt710-final.rle').write_bytes(data+b' ' if forged else data)
                return api['capture_serial'](p)
            normalized=score(body)
            decoded = [json.loads(line.split(' ',1)[1]) for line in normalized.splitlines()
                       if line.startswith('GT710_CASE_HEAP ')]
            self.assertEqual(len(decoded), 2)
            for row in decoded:
                self.assertEqual(set(row['values']),set(names))
                self.assertEqual([row['values'][n] for n in names],[1]+[i*123456789 for i in range(1,len(names))])
            rows=[json.loads(line.split(' ',1)[1]) for line in body.decode().splitlines()]
            words = rows[0]['words_v1']
            for bad in [[], words[:-1], [True]*len(words), [1<<64]*len(words)]:
                altered=json.loads(json.dumps(rows))
                altered[0]['words_v1'] = bad
                data=''.join('GT710_CASE_HEAP '+json.dumps(row,separators=(',',':'))+'\n' for row in altered).encode()
                with self.assertRaises(ValueError):score(data)
            # The scorer also accepts the previous cost-only compact envelope.
            legacy = [dict(row, values={k: v for k, v in row['values'].items()
                                   if k not in api['CASE_COST_FIELDS']})
                      for row in decoded]
            for current, old in zip(decoded, legacy):
                old['values']['costs_v1'] = [current['values'][k] for k in api['CASE_COST_FIELDS']]
            def encode(rows):
                return ''.join('GT710_CASE_HEAP ' + json.dumps(row) + '\n' for row in rows).encode()
            legacy_decoded = [json.loads(line.split(' ', 1)[1])
                              for line in score(encode(legacy)).splitlines()
                              if line.startswith('GT710_CASE_HEAP ')]
            self.assertEqual(legacy_decoded, decoded)
            costs = legacy[0]['values']['costs_v1']
            for bad in [[], costs[:-1], [True]*len(costs), [1<<64]*len(costs)]:
                legacy[0]['values']['costs_v1'] = bad
                with self.assertRaises(ValueError):score(encode(legacy))
            with self.assertRaises(ValueError):score(body,forged=True)

    def test_phase_fields_reach_the_case_scorer(self):
        files = ['kernel/src/gpu/gk208/cost.rs', 'libs/gpu-abi/src/heap_trace.rs', 'scripts/metal/gt710-suite']
        for path in files:
            text = (ROOT / path).read_text()
            for phase in ['scratch_prepare', 'scratch_copy', 'draw_execute', 'native_submit']:
                for suffix in ['_n', '_ns']:
                    self.assertIn('"' + phase + suffix + '"' if path.endswith('.rs') else
                                  "'" + phase + suffix + "'", text, (path, phase, suffix))


if __name__ == '__main__':
    unittest.main()
