#!/usr/bin/env python3
"""What userspace/programs/build.sh asks Cargo to build (build_plan.py). Nothing is compiled here."""
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'userspace/programs'))
import build_plan

LAYOUT = 'dir bin 0755 0 0\nbin * usr/bin 0755 0\n'
PROGRAMS = ['bwm', 'hello_std_real', 'suite-gui-apps', 'suite-rust-host']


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
        return build_plan.plan(list(names), {'userland': self.metadata}, PROGRAMS, LAYOUT, ['guskit', 'lan'])

    def test_the_fewest_calls_build_what_is_asked_for_and_nothing_else(self):
        # Everything: fixtured asks its library for a feature that wget must not get.
        self.assertEqual(self.plan(), [
            ('programs', []),
            ('guskit/app', ['guskit', 'lan']),
            ('userland', ['cat', 'bracket', 'mkfs-ext2', 'wget']),
            ('userland', ['fixtured']),
            ('artifacts', ['suite-ui-testing', 'suite-gui-apps', 'ui-runner-fixture_test'])])
        self.assertEqual(self.plan('cat'), [('userland', ['cat'])])
        self.assertEqual(self.plan('guskit', 'cat'), [('guskit/app', ['guskit']), ('userland', ['cat'])])
        self.assertEqual(self.plan('[', 'mkfs.ext2', 'bwm', 'suite-gui-apps', 'cat', 'cat'), [
            ('programs', ['bwm']), ('artifacts', ['suite-gui-apps']),
            ('userland', ['bracket', 'mkfs-ext2', 'cat'])])
        self.assertEqual(self.plan('hello_world'), [('programs', ['hello_std_real'])])
        for name in ('nosuch', 'text', 'suite-rust-host'):
            with self.subTest(name), self.assertRaises(SystemExit):
                self.plan(name)

    def test_an_image_without_the_paint_program_is_refused(self):
        for names in ([], ['guskit']):
            with self.subTest(names), self.assertRaises(SystemExit) as refused:
                build_plan.plan(names, {'userland': self.metadata}, PROGRAMS, LAYOUT, ['paint', 'lan'])
            self.assertIn('guskit', refused.exception.code)

    def test_a_staged_program_has_the_name_the_whole_build_installs(self):
        source = (ROOT / 'userspace/programs/build.sh').read_text()
        stage = source[source.index('    if [[ -n "$STAGE" ]]; then'):source.index('# Step 1b:')]
        renamed = re.findall(r'^    "([\w-]+):([\w-]+)"$', source, re.M)
        self.assertTrue(renamed)
        release = self.directory / 'target/arch/release'
        release.mkdir(parents=True)
        for name, _ in [*renamed, ('bwm', 'bwm')]:
            (release / name).write_text(name)
        subprocess.run(['bash', '-ec', 'if true; then\n' + stage], check=True, env={
            **os.environ, 'SCRIPT_DIR': str(self.directory), 'TARGET_DIR': 'arch',
            'STAGE': str(self.directory / 'stage'),
            'BUILD_PLAN': 'programs bwm ' + ' '.join(name for name, _ in renamed)})
        self.assertEqual({path.name: path.read_text() for path in (self.directory / 'stage').iterdir()},
                         {f'{installed}.elf': name for name, installed in [*renamed, ('bwm', 'bwm')]})

    def test_the_programs_workspace_has_a_tracked_lock(self):
        lock = 'userspace/programs/Cargo.lock'
        subprocess.run(['git', '-C', ROOT, 'ls-files', '--error-unmatch', lock], check=True, stdout=subprocess.DEVNULL)


if __name__ == '__main__':
    unittest.main()
