"""A namespace create can progress while mapped data writeback is in flight."""
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


class MountDataIo(unittest.TestCase):
    def test_service_releases_namespace_before_data_write(self):
        # writeback.rs's service loop and mapped_service.rs, built unmodified.
        ext2 = (ROOT / 'kernel/src/fs/ext2/mod.rs').read_text()
        self.assertIn('mod mapped_service;\nuse mapped_service::service_mapped_writeback;', ext2)
        source = (ROOT / 'tests/fixtures/ext2_mapped_service.rs').read_text().replace('@ROOT@', str(ROOT))
        with tempfile.TemporaryDirectory(prefix='breenix-ext2-mapped-service-') as tmp:
            fixture = Path(tmp) / 'service.rs'
            binary = fixture.with_suffix('')
            fixture.write_text(source)
            subprocess.run(['rustc', '--edition=2021', '-Dwarnings', '--test', str(fixture), '-o', str(binary)],
                           check=True, timeout=60)
            result = subprocess.run([binary], capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('1 passed', result.stdout)

    def test_reserved_blocks_transfer_without_namespace_and_publish_after_data(self):
        # kernel/src/fs/ext2/mapped_transfer.rs and memory/file_map_disk.rs,
        # built in tools/ext2-host-tests against the real ext2 allocator.
        cases = [f'mapped_transfer_tests::{name}' for name in (
            'reserved_blocks_transfer_without_namespace_and_publish_after_data',
            'failed_transfer_publishes_no_pointer_and_returns_its_reservations',
            'counts_move_between_groups_with_an_unchanged_total',
        )]
        result = subprocess.run(
            ['cargo', 'test', '--manifest-path', 'tools/ext2-host-tests/Cargo.toml', '--lib', '--',
             '--exact', *cases],
            cwd=ROOT, capture_output=True, text=True, timeout=600,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for case in cases:
            self.assertIn(f'test {case} ... ok', result.stdout)


if __name__ == '__main__':
    unittest.main()
