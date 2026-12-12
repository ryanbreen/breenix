"""Exercise the SCREEN sink and UART producer routing without a guest boot."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


def function(source, signature):
    start = source.index(signature)
    brace = source.index('{', start)
    depth = 1
    end = brace + 1
    while depth:
        depth += (source[end] == '{') - (source[end] == '}')
        end += 1
    return source[start:end]


class Evidence(unittest.TestCase):
    def test_screen_bytes_never_reach_console_or_producer_capture(self):
        suite = (ROOT / 'libs/libbreenix/src/suite.rs').read_text()
        self.assertIn('screen::emit(&checkpoint)', suite)
        host = subprocess.check_output(['rustc', '-vV'], text=True).split('host: ')[1].splitlines()[0]
        target = 'x86_64-' + host.split('-', 1)[1]
        with tempfile.TemporaryDirectory() as d:
            binary = Path(d) / 'check'
            subprocess.run(['rustc', '--edition=2021', '--target', target, '--test', '-Dwarnings',
                            str(ROOT / 'tests/fixtures/screen_evidence.rs'), '-o', str(binary)], check=True)
            subprocess.run([str(binary), '--test-threads=1'], check=True)


if __name__ == '__main__':
    unittest.main()
