"""Exercise the SDK builder's pin lookup without running its build stages."""

from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]


class BuildSdkPinTest(unittest.TestCase):
    def assert_pin(self, checkout, expected):
        script = (ROOT / 'scripts/build-sdk.sh').read_text()
        # Run the production assignments without setting up a toolchain or a build root.
        lookup = script.split('# The pinned Rust library.\n', 1)[1].split('# E6 std', 1)[0]
        result = subprocess.run(
            ['bash', '-ec', 'die() { echo "$*" >&2; exit 1; }\nCHECKOUT=$1\n'
             + lookup + '\nprintf "%s\\0" "$FORK_COMMIT" "$FORK_REPO"', 'pin-lookup', str(checkout)],
            check=True, capture_output=True, text=True,
        )
        commit, repo, _ = result.stdout.split('\0')
        for key, actual in [('commit', commit), ('repo', repo)]:
            with self.subTest(key=key):
                self.assertEqual(actual, expected[key])

    def test_checkout_pin(self):
        pin = tomllib.loads((ROOT / 'rust-fork.toml').read_text())
        self.assert_pin(ROOT, pin)

    def test_hosted_table_can_override_both_keys(self):
        ordinary = {'commit': '1' * 40, 'repo': 'https://example.invalid/ordinary.git'}
        with tempfile.TemporaryDirectory() as directory:
            checkout = Path(directory)
            (checkout / 'rust-fork.toml').write_text(
                f'commit = "{ordinary["commit"]}"\n'
                f'repo = "{ordinary["repo"]}"\n'
                '\n  [hosted] # Separate pin for hosted targets\n'
                f'commit = "{"2" * 40}"\n'
                'repo = "https://example.invalid/hosted.git"\n'
            )
            self.assert_pin(checkout, ordinary)


if __name__ == '__main__':
    unittest.main()
