#!/usr/bin/env python3
"""Build lanes (scripts/lanes.py): one task in a folder at a time, and no work lost."""
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import time
import unittest
import unittest.mock

ROOT = Path(__file__).resolve().parents[1]


# A step of the lane's preparation that says its pid and stays, if the test asks it to.
HOLD = '#!/bin/sh\n[ "$LANES_TEST_HOLD" != {} ] || {{ echo $$ > "$LANES_TEST_PID"; exec sleep 100; }}\n'


class LanesTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.repo = Path(temporary.name).resolve() / 'repo'
        self.lanes = self.repo.parent / 'lanes'
        (self.repo / 'scripts').mkdir(parents=True)
        shutil.copy2(ROOT / 'scripts/lanes.py', self.repo / 'scripts')
        fork = self.repo / 'scripts/rust-fork.sh'
        fork.write_text(HOLD.format('sync'))
        fork.chmod(0o755)
        (self.repo / 'same').write_text('same')
        (self.repo / 'edited').write_text('one')
        self.git('init', '--quiet', '-b', 'main')
        hook = self.repo / '.git/hooks/post-checkout'
        hook.parent.mkdir(exist_ok=True)
        hook.write_text(HOLD.format('checkout'))
        hook.chmod(0o755)
        self.git('add', '.')
        self.commit('one')
        self.git('switch', '--quiet', '-c', 'topic')
        (self.repo / 'edited').write_text('two')
        self.commit('two')
        self.git('switch', '--quiet', 'main')

    def git(self, *args):
        subprocess.run(['git', '-C', self.repo, *args], check=True)

    def commit(self, message):
        self.git('-c', 'user.name=t', '-c', 'user.email=t@example.com', 'commit', '--quiet', '-am', message)

    def start(self, *arguments, **environment):
        process = subprocess.Popen(['python3', self.repo / 'scripts/lanes.py', *arguments], text=True,
                                   env={**os.environ, 'BREENIX_LANES_DIR': str(self.lanes), **environment},
                                   stdout=subprocess.PIPE)
        self.addCleanup(process.stdout.close)
        return process

    def run_in(self, *arguments):
        done = self.start('run', '--task', 'test', *arguments)
        output, _ = done.communicate(timeout=60)
        self.assertEqual(done.returncode, 0)
        return output.split()

    def status(self):
        return json.loads(self.start('status').communicate(timeout=60)[0])

    def test_a_folder_has_one_task_until_its_command_ends(self):
        tasks, commands = [], []
        for number in range(1, 8):
            tasks.append(self.start('run', '--task', f'task {number}', '--commit', 'main', '--',
                                    'sh', '-c', 'echo $$ $PWD; exec sleep 100'))
            if number < 7:
                command, folder = tasks[-1].stdout.readline().split()
                self.addCleanup(subprocess.run, ['kill', command], stderr=subprocess.DEVNULL)
                self.assertEqual(folder, f'{self.lanes}/lane-{number}')
                commands.append(int(command))
        deadline = time.monotonic() + 30
        while [entry['task'] for entry in self.status()['waiting']] != ['task 7']:
            self.assertLess(time.monotonic(), deadline)
        tasks[2].send_signal(signal.SIGKILL)
        tasks[2].wait()
        self.assertEqual(self.status()['lanes'][2]['task'], 'task 3')
        os.kill(commands[2], signal.SIGTERM)
        command, folder = tasks[6].stdout.readline().split()
        self.assertEqual(folder, f'{self.lanes}/lane-3')
        status = self.status()
        self.assertEqual((status['lanes'][2]['task'], status['waiting']), ('task 7', []))
        for task in (*tasks[:2], *tasks[3:]):
            task.terminate()
            task.wait()
        self.assertEqual({lane['task'] for lane in self.status()['lanes']}, {None})

    def test_a_lane_stays_taken_while_a_killed_task_is_still_preparing_it(self):
        pipe = self.repo.parent / 'pid'
        os.mkfifo(pipe)
        for lane, (step, kill) in enumerate([('checkout', signal.SIGKILL), ('sync', signal.SIGKILL),
                                             ('sync', signal.SIGINT)], 1):
            with self.subTest(step=step, signal=kill.name):
                task = self.start('run', '--task', step, '--commit', 'main', '--', 'true',
                                  LANES_TEST_HOLD=step, LANES_TEST_PID=str(pipe))
                held = pipe.read_text().strip()
                self.addCleanup(subprocess.run, ['kill', held], stderr=subprocess.DEVNULL)
                task.send_signal(kill)
                task.wait()
                self.assertEqual(self.status()['lanes'][lane - 1]['task'], step)
                self.assertEqual(self.run_in('--commit', 'main', '--', 'pwd'), [f'{self.lanes}/lane-{lane + 1}'])

    def test_a_move_keeps_unchanged_files_and_uncommitted_work(self):
        show = ['--', 'sh', '-c', 'python3 -c "import os; print(os.stat(\'same\').st_mtime_ns)"; cat edited']
        before, after = self.run_in('--commit', 'main', *show), self.run_in('--branch', 'topic', *show)
        self.assertEqual((before[0], before[1], after[1]), (after[0], 'one', 'two'))
        self.run_in('--branch', 'topic', '--', 'sh', '-c', 'echo work > edited')
        self.assertEqual(self.run_in('--commit', 'main', '--', 'pwd'), [f'{self.lanes}/lane-2'])
        self.assertEqual((self.lanes / 'lane-1/edited').read_text(), 'work\n')

    def test_wonderland_moves_only_what_differs_and_is_read_with_breenix_s_library(self):
        shared, at = self.repo.parent / 'wonderland', self.repo / 'userland'
        def commit(**files):
            for name, text in {'userland/Cargo.lock': 'lock', 'libs/libbreenix/lib': 'placeholder', **files}.items():
                (shared / name).parent.mkdir(parents=True, exist_ok=True)
                (shared / name).write_text(text)
            for words in (['init', '--quiet', '-b', 'main'], ['add', '.'],
                          ['-c', 'user.name=t', '-c', 'user.email=t@example.com', 'commit', '--quiet', '-m', 'x']):
                subprocess.run(['git', '-C', shared, *words], check=True)
            return subprocess.check_output(['git', '-C', shared, 'rev-parse', 'HEAD'], text=True).strip()
        def move(name):
            subprocess.run([self.repo / 'scripts/lanes.py', 'wonderland', name], check=True, stdout=subprocess.DEVNULL)
        old, new = commit(**{'userland/cat': 'one', 'userland/tar': 'one'}), commit(**{'userland/cat': 'two'})
        (self.repo / 'libs/libbreenix').mkdir(parents=True)
        (self.repo / 'libs/libbreenix/lib').write_text('real')
        at.symlink_to('build/wonderland/userland')
        move(old)
        same = (at / 'tar').stat().st_mtime_ns
        (at / 'Cargo.lock').write_text('changed by Cargo')
        move('main')
        self.assertEqual(((at / 'cat').read_text(), (at / 'Cargo.lock').read_text()), ('two', 'lock'))
        self.assertEqual((at / 'tar').stat().st_mtime_ns, same)
        self.assertEqual((at.resolve().parent / 'libs/libbreenix/lib').read_text(), 'real')
        move(old)
        self.assertEqual((at / 'cat').read_text(), 'one')
        self.assertEqual((shared / 'userland/cat').read_text(), 'two')
        # Another clone than the one that the folder is a worktree of.
        clone = self.repo.parent / 'clone'
        subprocess.run(['git', 'clone', '--quiet', shared, clone], check=True)
        shared = clone
        commit(**{'userland/cat': 'three'})
        with unittest.mock.patch.dict(os.environ, WONDERLAND=str(clone)):
            move('main')
        self.assertEqual(((at / 'cat').read_text(), (at / 'tar').stat().st_mtime_ns), ('three', same))

    def test_gus_kit_comes_from_the_repository_beside_the_main_checkout(self):
        kit, at = self.repo.parent / 'guskit', self.repo / 'guskit'
        at.symlink_to('build/guskit')
        def commit(text):
            (kit / 'app').mkdir(parents=True, exist_ok=True)
            (kit / 'app/main.rs').write_text(text)
            for words in (['init', '--quiet', '-b', 'main'], ['add', '.'],
                          ['-c', 'user.name=t', '-c', 'user.email=t@example.com', 'commit', '--quiet', '-m', 'x']):
                subprocess.run(['git', '-C', kit, *words], check=True)
            return subprocess.check_output(['git', '-C', kit, 'rev-parse', 'HEAD'], text=True).strip()
        def move(*name):
            return subprocess.check_output([self.repo / 'scripts/lanes.py', 'guskit', *name], text=True).strip()
        old, new = commit('one'), commit('two')
        self.assertEqual((move(), (at / 'app/main.rs').read_text()), (new, 'two'))
        self.assertEqual((move(old), (at / 'app/main.rs').read_text()), (old, 'one'))
        self.assertEqual(move(str(kit)), new)
        # A Breenix without the link builds a Gus Kit of its own, and not the one asked for.
        asked = self.start('run', '--task', 'test', '--commit', 'main', '--guskit', old, '--', 'true')
        asked.communicate(timeout=60)
        self.assertNotEqual(asked.returncode, 0)

    def test_breengel_is_the_commit_that_breenix_names_until_another_is_asked_for(self):
        shared, network, at = self.repo.parent / 'breengel', self.repo.parent / 'network', self.repo / 'breengel'
        at.symlink_to('build/breengel')
        def commit(repo, text):
            repo.mkdir(exist_ok=True)
            (repo / 'lib.rs').write_text(text)
            for words in (['init', '--quiet', '-b', 'main'], ['add', '.'],
                          ['-c', 'user.name=t', '-c', 'user.email=t@example.com', 'commit', '--quiet', '-m', 'x']):
                subprocess.run(['git', '-C', repo, *words], check=True)
            return subprocess.check_output(['git', '-C', repo, 'rev-parse', 'HEAD'], text=True).strip()
        def move(*name):
            commit = subprocess.check_output([self.repo / 'scripts/lanes.py', 'breengel', *name], text=True).strip()
            return commit, (at / 'lib.rs').read_text()
        def name(commit):
            (self.repo / 'breengel.toml').write_text(f'repo = "{network}"\ncommit = "{commit}"\n')
        old, new = commit(shared, 'one'), commit(shared, 'two')
        name(old)
        self.assertEqual((move(), move('main'), move()), ((old, 'one'), (new, 'two'), (old, 'one')))
        # The clone beside Breenix has not fetched the commit yet.
        newer = commit(network, 'three')
        name(newer)
        self.assertEqual(move(), (newer, 'three'))

        def ask(*words):
            done = subprocess.run([self.repo / 'scripts/lanes.py', 'named', *words], text=True, capture_output=True)
            return done.returncode, len(done.stderr.splitlines()), (at / 'lib.rs').read_text()
        self.assertEqual(ask(), (0, 0, 'three'))
        # A pull brings another name.
        name(new)
        self.assertEqual((ask(), ask('--place'), ask()), ((1, 1, 'three'), (0, 0, 'two'), (0, 0, 'two')))
        # A build leaves a commit that somebody asked for, and changes, and says so.
        move(old)
        self.assertEqual(ask('--place'), (1, 1, 'one'))
        move()
        (at / 'lib.rs').write_text('tried')
        self.assertEqual(ask('--place'), (1, 1, 'tried'))
        for asked in ([], [old]):
            done = subprocess.run([self.repo / 'scripts/lanes.py', 'breengel', *asked], capture_output=True)
            self.assertEqual((done.returncode, (at / 'lib.rs').read_text()), (1, 'tried'))

    def test_a_lane_whose_breengel_has_changes_is_passed_over(self):
        shared = self.repo.parent / 'breengel'
        shared.mkdir()
        (shared / 'lib.rs').write_text('named')
        for words in (['init', '--quiet', '-b', 'main'], ['add', '.'],
                      ['-c', 'user.name=t', '-c', 'user.email=t@example.com', 'commit', '--quiet', '-m', 'x']):
            subprocess.run(['git', '-C', shared, *words], check=True)
        commit = subprocess.check_output(['git', '-C', shared, 'rev-parse', 'HEAD'], text=True).strip()
        (self.repo / 'breengel').symlink_to('build/breengel')
        (self.repo / 'breengel.toml').write_text(f'repo = "{shared}"\ncommit = "{commit}"\n')
        (self.repo / '.gitignore').write_text('build/\n')
        self.git('add', '.')
        self.commit('links')
        show = ['--commit', 'main', '--', 'sh', '-c', 'pwd; cat breengel/lib.rs; echo changed > breengel/lib.rs']
        self.assertEqual(self.run_in(*show), [f'{self.lanes}/lane-1', 'named'])
        self.assertEqual(self.run_in(*show), [f'{self.lanes}/lane-2', 'named'])
        self.assertEqual((self.lanes / 'lane-1/breengel/lib.rs').read_text(), 'changed\n')

    def test_a_pinned_program_with_local_changes_is_refused(self):
        shared, at = self.repo.parent / 'yescrypt-hash', self.repo / 'build/yescrypt-hash'
        def commit(**files):
            shared.mkdir(exist_ok=True)
            for name, text in files.items():
                (shared / name).write_text(text)
            for words in (['init', '--quiet', '-b', 'main'], ['add', '.'],
                          ['-c', 'user.name=t', '-c', 'user.email=t@example.com', 'commit', '--quiet', '-m', 'x']):
                subprocess.run(['git', '-C', shared, *words], check=True)
            return subprocess.check_output(['git', '-C', shared, 'rev-parse', 'HEAD'], text=True).strip()
        def put(pin):
            (self.repo / 'yescrypt-hash.toml').write_text(f'repo = "{shared}"\ncommit = "{pin}"\n')
            done = subprocess.run([self.repo / 'scripts/lanes.py', 'yescrypt-hash'], text=True, capture_output=True)
            return done.returncode, done.stdout.strip(), str(at) in done.stderr
        old, new = commit(main='one', other='one'), commit(other='two')
        self.assertEqual((put(old), put(old)), ((0, old, False),) * 2)
        (at / 'main').write_text('edited')
        self.assertEqual(put(old), (1, '', True))
        # The next commit has the same main, so git moves the folder and keeps the edit.
        self.assertEqual(put(new), (1, '', True))
        self.assertEqual(((at / 'main').read_text(), (at / 'other').read_text()), ('edited', 'two'))
        (at / 'main').write_text('one')
        self.assertEqual(put(new), (0, new, False))
        # Cargo runs a build.rs that no commit has.
        (at / 'build.rs').write_text('new')
        self.assertEqual(put(new), (1, '', True))


if __name__ == '__main__':
    unittest.main()
