"""The macOS BreenFS root converter builds this checkout's tools with its pinned toolchain."""
from pathlib import Path
import os
import re
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
FAKE_DOCKER = '''#!/bin/sh
printf '%s\\n' "$*" >> "$DOCKER_LOG"
[ "$1" = build ] && echo sha256:fixture
exit 0
'''


class ConverterToolchainTest(unittest.TestCase):
    def test_container_uses_the_pinned_channel(self):
        # tools/breenfs declares #![feature(allocator_api)] (a9e25191), which a stable
        # compiler refuses with E0554, so the macOS conversion failed in the container.
        channel = re.search(r'^channel = "([^"]+)"$', (ROOT / 'rust-toolchain.toml').read_text(), re.M)[1]
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            bin_dir = directory / 'bin'
            bin_dir.mkdir()
            for name, body in (('docker', FAKE_DOCKER), ('uname', '#!/bin/sh\necho Darwin\n')):
                (bin_dir / name).write_text(body)
                (bin_dir / name).chmod(0o755)
            image = directory / 'ext2.img'
            image.write_bytes(b'')
            log = directory / 'docker.log'
            environment = dict(os.environ, PATH=f'{bin_dir}:{os.environ["PATH"]}', DOCKER_LOG=str(log))
            subprocess.run(['bash', str(ROOT / 'scripts/create-breenfs-root.sh'), str(image),
                            str(directory / 'root.img')], check=True, env=environment, capture_output=True)
            build, run = log.read_text().splitlines()
        self.assertTrue(build.startswith('build '), build)
        self.assertIn(f'--build-arg TOOLCHAIN={channel}', build)
        self.assertTrue(run.startswith('run '), run)
        self.assertIn(f'-e RUSTUP_TOOLCHAIN={channel} ', run)


if __name__ == '__main__':
    unittest.main()
