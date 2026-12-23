#!/usr/bin/env python3
"""What userspace/programs/build.sh asks Cargo to build (build_plan.py). No Cargo runs here."""
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'userspace/programs'))
import build_plan

LAYOUT = 'dir bin 0755 0 0\nbin * usr/bin 0755 0\n'
PROGRAMS = ['bwm', 'suite-gui-apps', 'suite-rust-host']


class BuildPlanTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.metadata = {'packages': [], 'workspace_members': []}
        self.package('text', program=False)
        self.package('tls', program=False, features={'fixture': []})
        for name in ('cat', 'bracket', 'mkfs-ext2'):
            self.package(name, uses=[('text', [], None)])
        # A test server and a client that ask different things of one library.
        self.package('wget', uses=[('text', [], None), ('tls', [], None)])
        self.package('fixtured', uses=[('tls', ['fixture'], None)])

    def package(self, name, uses=(), program=True, features=None):
        manifest = self.directory / name / 'Cargo.toml'
        (manifest.parent / 'src').mkdir(parents=True)
        manifest.write_text(f'[package]\nname = "{name}"\n')
        if program:
            (manifest.parent / 'src/main.rs').write_text('')
        self.metadata['workspace_members'].append(name)
        self.metadata['packages'].append({
            'id': name, 'name': name, 'manifest_path': str(manifest), 'features': features or {},
            'targets': [{'name': name, 'kind': ['bin' if program else 'lib']}],
            'dependencies': [{'name': used, 'features': wanted, 'target': target, 'kind': None,
                              'uses_default_features': True} for used, wanted, target in uses]})

    def plan(self, *names):
        return build_plan.plan(list(names), self.metadata, PROGRAMS, LAYOUT)

    def test_the_fewest_calls_build_what_is_asked_for_and_nothing_else(self):
        # Everything: fixtured asks its library for a feature that wget must not get.
        self.assertEqual(self.plan(), [
            ('programs', []),
            ('userland', ['cat', 'bracket', 'mkfs-ext2', 'wget']),
            ('userland', ['fixtured']),
            ('artifacts', ['suite-ui-testing', 'suite-gui-apps', 'ui-runner-fixture_test'])])
        self.assertEqual(self.plan('cat'), [('userland', ['cat'])])
        self.assertEqual(self.plan('[', 'mkfs.ext2', 'bwm', 'suite-gui-apps', 'cat', 'cat'), [
            ('programs', ['bwm']), ('artifacts', ['suite-gui-apps']),
            ('userland', ['bracket', 'mkfs-ext2', 'cat'])])
        for name in ('nosuch', 'text', 'suite-rust-host'):
            with self.subTest(name), self.assertRaises(SystemExit):
                self.plan(name)


if __name__ == '__main__':
    unittest.main()
